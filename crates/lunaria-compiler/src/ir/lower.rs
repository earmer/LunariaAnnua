//! AST -> flat SSA IR lowering (`lower_function`).
//!
//! Lowers scalar, control-flow (`if`, `while`, `for` range, `break`, `continue`),
//! 1-slot array (`ArrGet1`/`ArrSet1`), and call constructs into flat SSA IR
//! with explicit loop preheaders so `pass_array_licm` and `pass_bce` can hoist
//! `ArrHdr` and bounds checks out of hot loops.
//!
//! Returns `Ok(None)` for functions containing constructs not yet represented
//! in the flat SSA IR (e.g. `match`, `map`, `slice`, `if let`, `str`, `optional`),
//! allowing `Codegen` to fall back cleanly.

use std::collections::{HashMap, HashSet};

use lunaria_syntax::{AssignOp, AstId, AstNode, BinOp, Span, UnaryOp, line_col_from_offset};

use super::{BlockId, CmpOp, DEF_PARAM, InstOp, IrFunc, IrType, LowerError, Terminator, ValId};
use crate::checker::{CheckedProgram, FnId};
use crate::resolver::{LoadedModule, ModuleGraph};
use crate::types::{ModuleId, Type};

/// Lowers `fn_id` to `IrFunc`, or returns `Ok(None)` if it uses a construct
/// not supported by the SSA IR lowerer.
pub fn lower_function(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
    fn_id: FnId,
    file_id: Option<u32>,
) -> Result<Option<IrFunc>, LowerError> {
    for s in &checked.structs {
        let total = struct_total_slots(checked, s.id, 0);
        if total > 255 {
            return Err(LowerError::at(
                s.id.module,
                s.span,
                format!("struct `{}` exceeds the 255-slot limit ({total} slots)", s.name),
            ));
        }
    }
    let f = &checked.functions[fn_id.0];
    let module = graph.get(f.module);
    let AstNode::FnDecl {
        receiver,
        body,
        ..
    } = *module.arena.get(f.ast_id)
    else {
        return Ok(None);
    };

    let Some(ret_ty) = lower_type(checked, &f.ret) else {
        return Ok(None);
    };

    let mut func = IrFunc::new(fn_id, f.name.clone(), ret_ty);
    let entry = func.new_block();

    let mut env: HashMap<String, EnvVal> = HashMap::new();
    if let Some(rid) = receiver
        && let AstNode::Param {
            name,
            ..
        } = *module.arena.get(rid)
        && let Some(rty) = &f.receiver_type
    {
        let Some(ev) = bind_param(&mut func, checked, rty) else {
            return Ok(None);
        };
        env.insert(module.interner.resolve(name).to_string(), ev);
    }
    for p in &f.params {
        let Some(ev) = bind_param(&mut func, checked, &p.ty) else {
            return Ok(None);
        };
        env.insert(p.name.clone(), ev);
    }

    let mut lowerer = Lowerer {
        graph,
        checked,
        module,
        mod_id: f.module,
        file_id,
        current_span: f.span,
        func,
        cur_bb: entry,
        env,
        terminated: false,
        loops: Vec::new(),
    };
    lowerer.set_span(f.span);

    let lowered = lowerer
        .lower_stmt(body)
        .map_err(|msg| LowerError::at(lowerer.mod_id, lowerer.current_span, msg))?;
    if !lowered {
        return Err(LowerError::at(
            lowerer.mod_id,
            lowerer.current_span,
            format!("unsupported construct in `{}`", f.name),
        ));
    }

    if !lowerer.terminated {
        let zero = lowerer.emit_const_i64(0);
        lowerer.func.set_term(
            lowerer.cur_bb,
            Terminator::Return {
                vals: vec![zero],
            },
        );
    }

    Ok(Some(lowerer.func))
}

fn struct_total_slots(
    checked: &CheckedProgram,
    id: crate::types::TypeDefId,
    depth: usize,
) -> usize {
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

fn lower_type(checked: &CheckedProgram, ty: &Type) -> Option<IrType> {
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
                def: crate::types::TypeDefId {
                    module: ModuleId(0),
                    index: usize::MAX - 1,
                },
                slots: w,
            })
        }
        Type::Slice(_) | Type::Str => Some(IrType::Struct {
            def: crate::types::TypeDefId {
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum EnvVal {
    Scalar(ValId),
    Struct(Vec<ValId>),
}

impl EnvVal {
    fn as_scalar(&self) -> Option<ValId> {
        match self {
            Self::Scalar(v) => Some(*v),
            Self::Struct(_) => None,
        }
    }
}

fn bind_param(func: &mut IrFunc, checked: &CheckedProgram, ty: &Type) -> Option<EnvVal> {
    match ty {
        Type::Slice(_) => {
            let arr = func.new_val(IrType::I64, DEF_PARAM);
            let meta = func.new_val(IrType::I64, DEF_PARAM);
            func.params.push((arr, IrType::I64, false));
            func.params.push((meta, IrType::I64, false));
            Some(EnvVal::Struct(vec![arr, meta]))
        }
        Type::Str => {
            let ptr = func.new_val(IrType::I64, DEF_PARAM);
            let len = func.new_val(IrType::I64, DEF_PARAM);
            func.params.push((ptr, IrType::I64, false));
            func.params.push((len, IrType::I64, false));
            Some(EnvVal::Struct(vec![ptr, len]))
        }
        Type::Struct(id) => {
            let s = checked.get_struct(*id)?;
            let mut vals = Vec::with_capacity(s.fields.len());
            for f in &s.fields {
                let ft = lower_type(checked, &f.ty)?;
                if ft.slots() != 1 {
                    return None;
                }
                let v = func.new_val(ft, DEF_PARAM);
                func.params.push((v, ft, false));
                vals.push(v);
            }
            Some(EnvVal::Struct(vals))
        }
        _ => {
            let ir_ty = lower_type(checked, ty)?;
            if ir_ty.slots() > 1 {
                return None;
            }
            let v = func.new_val(ir_ty, DEF_PARAM);
            func.params.push((v, ir_ty, false));
            Some(EnvVal::Scalar(v))
        }
    }
}

struct LoopInfo {
    header_bb: BlockId,
    exit_bb: BlockId,
    loop_vars: Vec<String>,
}

struct Lowerer<'a> {
    graph: &'a ModuleGraph,
    checked: &'a CheckedProgram,
    module: &'a LoadedModule,
    mod_id: ModuleId,
    file_id: Option<u32>,
    current_span: Span,
    func: IrFunc,
    cur_bb: BlockId,
    env: HashMap<String, EnvVal>,
    terminated: bool,
    loops: Vec<LoopInfo>,
}

impl<'a> Lowerer<'a> {
    fn expr_type(&self, id: AstId) -> Type {
        self.checked.expr_type(self.mod_id, id).cloned().unwrap_or(Type::I64)
    }

    fn emit_const_i64(&mut self, v: i64) -> ValId {
        self.func.push_inst(self.cur_bb, Some(IrType::I64), InstOp::ConstI64(v)).1.unwrap()
    }

    fn emit_assign_binop(
        &mut self,
        op: AssignOp,
        lhs: ValId,
        rhs: ValId,
        ty: &Type,
        ir_ty: IrType,
    ) -> ValId {
        self.func
            .push_inst(
                self.cur_bb,
                Some(ir_ty),
                InstOp::BinOp {
                    op: assign_to_bin(op),
                    lhs,
                    rhs,
                    is_float: ty.is_float(),
                    is_unsigned: ty.is_unsigned_int(),
                },
            )
            .1
            .unwrap()
    }

    fn emit_mem_load(&mut self, obj: ValId, slot_off: u8, is_arena: bool, ir_ty: IrType) -> ValId {
        let op = if is_arena {
            InstOp::LoadArenaField {
                ptr: obj,
                slot_off,
            }
        } else {
            InstOp::LoadField {
                obj,
                slot_off,
            }
        };
        self.func.push_inst(self.cur_bb, Some(ir_ty), op).1.unwrap()
    }

    fn emit_mem_store(&mut self, obj: ValId, slot_off: u8, is_arena: bool, val: ValId) {
        let op = if is_arena {
            InstOp::StoreArenaField {
                ptr: obj,
                slot_off,
                val,
            }
        } else {
            InstOp::StoreField {
                obj,
                slot_off,
                val,
            }
        };
        self.func.push_inst(self.cur_bb, None, op);
    }

    fn is_pure_bool_expr(&self, id: AstId) -> bool {
        match *self.module.arena.get(id) {
            AstNode::IntLit(_) | AstNode::BoolLit(_) | AstNode::Ident(_) => true,
            AstNode::Unary {
                operand,
                ..
            }
            | AstNode::FieldAccess {
                object: operand,
                ..
            } => self.is_pure_bool_expr(operand),
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => {
                !matches!(op, BinOp::Div | BinOp::Rem)
                    && self.is_pure_bool_expr(lhs)
                    && self.is_pure_bool_expr(rhs)
            }
            _ => false,
        }
    }

    /// Collects names of outer variables assigned inside `ast_id`.
    fn collect_assigned_vars(&self, ast_id: AstId, out: &mut HashSet<String>) {
        match *self.module.arena.get(ast_id) {
            AstNode::Block {
                stmts,
            } => {
                for &s in self.module.arena.slice(stmts) {
                    self.collect_assigned_vars(s, out);
                }
            }
            AstNode::Assign {
                target,
                ..
            } => match *self.module.arena.get(target) {
                AstNode::Ident(sym) => {
                    out.insert(self.module.interner.resolve(sym).to_string());
                }
                AstNode::FieldAccess {
                    object,
                    ..
                } => {
                    if let AstNode::Ident(sym) = *self.module.arena.get(object) {
                        out.insert(self.module.interner.resolve(sym).to_string());
                    }
                }
                _ => {}
            },
            AstNode::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.collect_assigned_vars(then_branch, out);
                if let Some(eb) = else_branch {
                    self.collect_assigned_vars(eb, out);
                }
            }
            AstNode::While {
                body,
                ..
            }
            | AstNode::For {
                body,
                ..
            } => {
                self.collect_assigned_vars(body, out);
            }
            AstNode::ExprStmt {
                expr,
            } => {
                self.collect_assigned_vars(expr, out);
            }
            _ => {}
        }
    }

    fn type_slots(&self, ty: &Type) -> u8 {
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

    fn shift_drop_masks(arc: u64, str_: u64, shift: u32) -> Option<(u64, u64)> {
        let fits = |m: u64| m == 0 || (shift < 64 && (64 - m.leading_zeros()) + shift <= 64);
        (fits(arc) && fits(str_))
            .then(|| (arc.checked_shl(shift).unwrap_or(0), str_.checked_shl(shift).unwrap_or(0)))
    }

    fn type_drop_masks(&self, ty: &Type) -> Result<(u64, u64), String> {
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

    fn struct_drop_masks(&self, id: crate::types::TypeDefId) -> Result<(u64, u64), String> {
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

    fn emit_str_retains(&mut self, ty: &Type, vals: &[ValId]) {
        match ty {
            Type::Str if vals.len() >= 2 => {
                self.func.push_inst(self.cur_bb, None, InstOp::StrRetain([vals[0], vals[1]]));
            }
            Type::Optional(inner) if vals.len() > 1 => {
                self.emit_str_retains(inner, &vals[1..]);
            }
            Type::Struct(id) => {
                if let Some(s) = self.checked.get_struct(*id) {
                    let fields: Vec<Type> = s.fields.iter().map(|f| f.ty.clone()).collect();
                    let mut off = 0usize;
                    for fty in fields {
                        let w = self.type_slots(&fty).max(1) as usize;
                        if off + w <= vals.len() {
                            self.emit_str_retains(&fty, &vals[off..off + w]);
                        }
                        off += w;
                    }
                }
            }
            _ => {}
        }
    }

    fn has_eager_default(&self, ty: &Type) -> bool {
        match ty {
            Type::DynArray(_) | Type::Map(..) => true,
            Type::Struct(id) => self
                .checked
                .get_struct(*id)
                .is_some_and(|s| s.fields.iter().any(|f| self.has_eager_default(&f.ty))),
            _ => false,
        }
    }

    fn emit_new_map(&mut self, key_ty: &Type, val_ty: &Type) -> Result<ValId, String> {
        if key_ty.is_int() && (val_ty.is_int() || val_ty.is_float() || *val_ty == Type::Bool) {
            return Ok(self
                .func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::ArcHandle),
                    InstOp::MapNew {
                        val_slots: 1,
                        key_kind: 0,
                    },
                )
                .1
                .unwrap());
        }
        let key_slots = self.type_slots(key_ty);
        let entry_w = key_slots + self.type_slots(val_ty).max(1);
        let (kam, ksm) = self.type_drop_masks(key_ty)?;
        let (vam, vsm) = self.type_drop_masks(val_ty)?;
        let (svam, svsm) = Self::shift_drop_masks(vam, vsm, u32::from(key_slots))
            .ok_or_else(|| "map entry exceeds 64-slot ARC drop mask limit".to_string())?;
        Ok(self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::ArcHandle),
                InstOp::ArrayNew {
                    elem_slots: entry_w,
                    arc_mask: kam | svam,
                    str_mask: ksm | svsm,
                },
            )
            .1
            .unwrap())
    }

    fn emit_default_vals(&mut self, ty: &Type) -> Result<Vec<ValId>, String> {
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

    fn field_offset(&self, ty: &Type, name: &str) -> Option<(u8, u8)> {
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

    /// Resolves a chain of `FieldAccess` on a local `EnvVal::Struct` into `(root_var_name, total_slot_off)`.
    fn resolve_local_struct_field(&self, expr_id: AstId) -> Option<(String, u8)> {
        let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(expr_id)
        else {
            return None;
        };
        let fname = self.module.interner.resolve(field);
        let obj_ty = self.expr_type(object);
        if !matches!(obj_ty, Type::Struct(_)) {
            return None;
        }
        let (off, _) = self.field_offset(&obj_ty, fname)?;
        match *self.module.arena.get(object) {
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym).to_string();
                if matches!(self.env.get(&name), Some(EnvVal::Struct(_))) {
                    Some((name, off))
                } else {
                    None
                }
            }
            AstNode::FieldAccess {
                ..
            } => {
                let (root, base_off) = self.resolve_local_struct_field(object)?;
                Some((root, base_off + off))
            }
            _ => None,
        }
    }

    /// Resolves a chain of `FieldAccess` on a `RefStruct` or `ArenaStruct` into `(base_obj_ast, total_slot_off, is_arena)`.
    fn resolve_mem_field(&self, expr_id: AstId) -> Option<(AstId, u8, bool)> {
        let AstNode::FieldAccess {
            object,
            field,
        } = *self.module.arena.get(expr_id)
        else {
            return None;
        };
        let fname = self.module.interner.resolve(field);
        let obj_ty = self.expr_type(object);
        let (off, _) = self.field_offset(&obj_ty, fname)?;
        if matches!(obj_ty, Type::RefStruct(_) | Type::ArenaStruct(_)) {
            return Some((object, off, matches!(obj_ty, Type::ArenaStruct(_))));
        }
        if let Some((base, base_off, is_arena)) = self.resolve_mem_field(object) {
            return Some((base, base_off + off, is_arena));
        }
        None
    }

    fn lower_scalar_cast(
        &mut self,
        val: ValId,
        src: &Type,
        dst: &Type,
    ) -> Result<Option<ValId>, String> {
        let Some(dst_ir) = lower_type(self.checked, dst) else {
            return Ok(None);
        };
        // CastKind codes matching `OP_CAST` in `csrc/vm_ops.inc`:
        // 0=I64->F64, 1=U64->F64, 2=F64->I64, 3=F64->U64,
        // 4=TruncI32, 5=TruncU8, 6=F64->F32, 7=Int->Bool, 8=F64->Bool
        let emit = |this: &mut Self, v: ValId, ty: IrType, kind: u8| -> ValId {
            this.func
                .push_inst(
                    this.cur_bb,
                    Some(ty),
                    InstOp::Cast {
                        val: v,
                        kind,
                    },
                )
                .1
                .unwrap()
        };
        let is_signed_int = |t: &Type| matches!(t, Type::I64 | Type::I32);
        let is_unsigned_int = |t: &Type| matches!(t, Type::U64 | Type::U8 | Type::Bool);
        let is_any_int = |t: &Type| is_signed_int(t) || is_unsigned_int(t);
        let is_float = |t: &Type| matches!(t, Type::F64 | Type::F32);

        let res = match (src, dst) {
            (s, d) if s == d => val,
            (s, Type::F64) if is_signed_int(s) => emit(self, val, IrType::F64, 0),
            (s, Type::F64) if is_unsigned_int(s) => emit(self, val, IrType::F64, 1),
            (s, Type::F32) if is_signed_int(s) => {
                let f = emit(self, val, IrType::F64, 0);
                emit(self, f, IrType::F64, 6)
            }
            (s, Type::F32) if is_unsigned_int(s) => {
                let f = emit(self, val, IrType::F64, 1);
                emit(self, f, IrType::F64, 6)
            }
            (Type::F64, Type::F32) => emit(self, val, IrType::F64, 6),
            (Type::F32, Type::F64) => val,
            (s, Type::I64) if is_float(s) => emit(self, val, IrType::I64, 2),
            (s, Type::U64) if is_float(s) => emit(self, val, IrType::U64, 3),
            (s, Type::I32) if is_float(s) => {
                let i = emit(self, val, IrType::I64, 2);
                emit(self, i, IrType::I64, 4)
            }
            (s, Type::U8) if is_float(s) => {
                let u = emit(self, val, IrType::U64, 3);
                emit(self, u, IrType::U64, 5)
            }
            (s, Type::I32) if is_any_int(s) => emit(self, val, IrType::I64, 4),
            (s, Type::U8) if is_any_int(s) => emit(self, val, IrType::U64, 5),
            (s, Type::I64 | Type::U64) if is_any_int(s) => {
                self.func.push_inst(self.cur_bb, Some(dst_ir), InstOp::Copy(val)).1.unwrap()
            }
            (s, Type::Bool) if is_any_int(s) => emit(self, val, IrType::Bool, 7),
            (s, Type::Bool) if is_float(s) => emit(self, val, IrType::Bool, 8),
            _ => return Ok(None),
        };
        Ok(Some(res))
    }

    fn set_span(&mut self, span: Span) {
        self.current_span = span;
        if let Some(fid) = self.file_id {
            let (line, _) =
                line_col_from_offset(self.module.source.as_bytes(), span.start as usize);
            self.func.cur_loc = Some((fid, line));
        }
    }

    fn lower_struct_expr(&mut self, expr_id: AstId) -> Result<Option<Vec<ValId>>, String> {
        self.set_span(self.module.arena.span(expr_id));
        match *self.module.arena.get(expr_id) {
            AstNode::NilLit => {
                let ty = self.expr_type(expr_id);
                if let Type::Optional(inner) = ty {
                    let w = self.type_slots(&inner).max(1) as usize + 1;
                    let mut vals = Vec::with_capacity(w);
                    for _ in 0..w {
                        vals.push(self.emit_const_i64(0));
                    }
                    return Ok(Some(vals));
                }
                Ok(None)
            }
            AstNode::StrLit(sym) => {
                let text = self.module.interner.resolve(sym).to_string();
                let len_val = self.func.new_val(IrType::I64, DEF_PARAM);
                let (iid, Some(ptr)) = self.func.push_inst(
                    self.cur_bb,
                    Some(IrType::I64),
                    InstOp::LoadStr {
                        text,
                        len_val,
                    },
                ) else {
                    return Ok(None);
                };
                self.func.val_defs[len_val.0 as usize] = iid;
                Ok(Some(vec![ptr, len_val]))
            }
            AstNode::FormatStr {
                parts,
            } => {
                let part_ids: Vec<AstId> = self.module.arena.slice(parts).to_vec();
                if part_ids.is_empty() {
                    let len_val = self.func.new_val(IrType::I64, DEF_PARAM);
                    let (iid, Some(ptr)) = self.func.push_inst(
                        self.cur_bb,
                        Some(IrType::I64),
                        InstOp::LoadStr {
                            text: String::new(),
                            len_val,
                        },
                    ) else {
                        return Ok(None);
                    };
                    self.func.val_defs[len_val.0 as usize] = iid;
                    return Ok(Some(vec![ptr, len_val]));
                }
                if part_ids.len() == 1
                    && let AstNode::StrLit(sym) = *self.module.arena.get(part_ids[0])
                {
                    let text = self.module.interner.resolve(sym).to_string();
                    let len_val = self.func.new_val(IrType::I64, DEF_PARAM);
                    let (iid, Some(ptr)) = self.func.push_inst(
                        self.cur_bb,
                        Some(IrType::I64),
                        InstOp::LoadStr {
                            text,
                            len_val,
                        },
                    ) else {
                        return Ok(None);
                    };
                    self.func.val_defs[len_val.0 as usize] = iid;
                    return Ok(Some(vec![ptr, len_val]));
                }
                let Some(buf) =
                    self.func.push_inst(self.cur_bb, Some(IrType::Ptr), InstOp::FmtNew).1
                else {
                    return Ok(None);
                };
                let default_spec = lunaria_vm::FmtSpec::default().pack();
                for pid in part_ids {
                    match *self.module.arena.get(pid) {
                        AstNode::StrLit(sym) => {
                            let text = self.module.interner.resolve(sym).to_string();
                            let len_val = self.func.new_val(IrType::I64, DEF_PARAM);
                            let (iid, Some(ptr)) = self.func.push_inst(
                                self.cur_bb,
                                Some(IrType::I64),
                                InstOp::LoadStr {
                                    text,
                                    len_val,
                                },
                            ) else {
                                return Ok(None);
                            };
                            self.func.val_defs[len_val.0 as usize] = iid;
                            self.func.push_inst(
                                self.cur_bb,
                                None,
                                InstOp::FmtPush {
                                    buf,
                                    val: ptr,
                                    val_hi: Some(len_val),
                                    kind: lunaria_vm::FMT_KIND_STR,
                                    spec_packed: default_spec,
                                },
                            );
                        }
                        AstNode::FormatPart {
                            expr,
                            spec,
                        } => {
                            let ety = self.expr_type(expr);
                            let vm_spec = lunaria_vm::FmtSpec {
                                width: spec.width.unwrap_or(0).min(255) as u8,
                                precision: spec
                                    .precision
                                    .map_or(lunaria_vm::FMT_NO_PRECISION, |p| p.min(254) as u8),
                                fill: spec.fill.map_or(b' ', |c| {
                                    if c.is_ascii() {
                                        c as u8
                                    } else {
                                        b' '
                                    }
                                }),
                                align: match spec.align {
                                    None => lunaria_vm::FMT_ALIGN_DEFAULT,
                                    Some(lunaria_syntax::FormatAlign::Left) => {
                                        lunaria_vm::FMT_ALIGN_LEFT
                                    }
                                    Some(lunaria_syntax::FormatAlign::Right) => {
                                        lunaria_vm::FMT_ALIGN_RIGHT
                                    }
                                    Some(lunaria_syntax::FormatAlign::Center) => {
                                        lunaria_vm::FMT_ALIGN_CENTER
                                    }
                                },
                                base: match spec.kind {
                                    None => lunaria_vm::FMT_BASE_DEC,
                                    Some(lunaria_syntax::FormatKind::HexLower) => {
                                        lunaria_vm::FMT_BASE_HEX_LOWER
                                    }
                                    Some(lunaria_syntax::FormatKind::HexUpper) => {
                                        lunaria_vm::FMT_BASE_HEX_UPPER
                                    }
                                    Some(lunaria_syntax::FormatKind::Binary) => {
                                        lunaria_vm::FMT_BASE_BIN
                                    }
                                    Some(lunaria_syntax::FormatKind::Octal) => {
                                        lunaria_vm::FMT_BASE_OCT
                                    }
                                },
                                zero_pad: spec.zero_pad,
                                alternate: spec.alternate,
                            };
                            let spec_packed = vm_spec.pack();
                            if ety == Type::Str {
                                let Some(sv) = self.lower_struct_expr(expr)? else {
                                    return Ok(None);
                                };
                                self.func.push_inst(
                                    self.cur_bb,
                                    None,
                                    InstOp::FmtPush {
                                        buf,
                                        val: sv[0],
                                        val_hi: Some(sv[1]),
                                        kind: lunaria_vm::FMT_KIND_STR,
                                        spec_packed,
                                    },
                                );
                            } else {
                                let Some(val) = self.lower_expr(expr)? else {
                                    return Ok(None);
                                };
                                let kind = match ety {
                                    Type::U64 | Type::U8 => lunaria_vm::FMT_KIND_U64,
                                    Type::F64 | Type::F32 => lunaria_vm::FMT_KIND_F64,
                                    Type::Bool => lunaria_vm::FMT_KIND_BOOL,
                                    _ => lunaria_vm::FMT_KIND_I64,
                                };
                                self.func.push_inst(
                                    self.cur_bb,
                                    None,
                                    InstOp::FmtPush {
                                        buf,
                                        val,
                                        val_hi: None,
                                        kind,
                                        spec_packed,
                                    },
                                );
                            }
                        }
                        _ => {}
                    }
                }
                let hi_val = self.func.new_val(IrType::I64, DEF_PARAM);
                let (iid, Some(lo_val)) = self.func.push_inst(
                    self.cur_bb,
                    Some(IrType::I64),
                    InstOp::FmtFinish {
                        buf,
                        hi_val,
                    },
                ) else {
                    return Ok(None);
                };
                self.func.val_defs[hi_val.0 as usize] = iid;
                Ok(Some(vec![lo_val, hi_val]))
            }
            AstNode::Binary {
                op: BinOp::Add,
                lhs,
                rhs,
            } if self.expr_type(lhs) == Type::Str => {
                let (Some(lv), Some(rv)) =
                    (self.lower_struct_expr(lhs)?, self.lower_struct_expr(rhs)?)
                else {
                    return Ok(None);
                };
                let hi_val = self.func.new_val(IrType::I64, DEF_PARAM);
                let (iid, Some(lo_val)) = self.func.push_inst(
                    self.cur_bb,
                    Some(IrType::I64),
                    InstOp::StrConcat {
                        lhs: [lv[0], lv[1]],
                        rhs: [rv[0], rv[1]],
                        hi_val,
                    },
                ) else {
                    return Ok(None);
                };
                self.func.val_defs[hi_val.0 as usize] = iid;
                Ok(Some(vec![lo_val, hi_val]))
            }
            AstNode::Call {
                callee,
                args,
                ..
            } if matches!(
                self.module.arena.get(callee),
                AstNode::FieldAccess { object, field }
                    if self.module.interner.resolve(*field) == "slice"
                        && self.expr_type(*object) == Type::Str
            ) =>
            {
                let AstNode::FieldAccess {
                    object,
                    ..
                } = *self.module.arena.get(callee)
                else {
                    unreachable!()
                };
                let arg_ids: Vec<AstId> = self.module.arena.slice(args).to_vec();
                if arg_ids.len() != 2 {
                    return Ok(None);
                }
                let Some(sv) = self.lower_struct_expr(object)? else {
                    return Ok(None);
                };
                let AstNode::CallArg {
                    value: start_ast,
                    ..
                } = *self.module.arena.get(arg_ids[0])
                else {
                    return Ok(None);
                };
                let AstNode::CallArg {
                    value: end_ast,
                    ..
                } = *self.module.arena.get(arg_ids[1])
                else {
                    return Ok(None);
                };
                let (Some(start), Some(end)) =
                    (self.lower_expr(start_ast)?, self.lower_expr(end_ast)?)
                else {
                    return Ok(None);
                };
                let hi_val = self.func.new_val(IrType::I64, DEF_PARAM);
                let (iid, Some(lo_val)) = self.func.push_inst(
                    self.cur_bb,
                    Some(IrType::I64),
                    InstOp::StrSlice {
                        src: [sv[0], sv[1]],
                        start,
                        end,
                        hi_val,
                    },
                ) else {
                    return Ok(None);
                };
                self.func.val_defs[hi_val.0 as usize] = iid;
                Ok(Some(vec![lo_val, hi_val]))
            }
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                match self.env.get(name) {
                    Some(EnvVal::Struct(vs)) => Ok(Some(vs.clone())),
                    _ => Ok(None),
                }
            }
            AstNode::FieldAccess {
                ..
            } => {
                if let Some((oname, off)) = self.resolve_local_struct_field(expr_id)
                    && let Some(EnvVal::Struct(vs)) = self.env.get(&oname)
                {
                    let w = self.type_slots(&self.expr_type(expr_id)).max(1) as usize;
                    if (off as usize) + w <= vs.len() {
                        return Ok(Some(vs[off as usize..off as usize + w].to_vec()));
                    }
                }
                if let Some((base_ast, off, is_arena)) = self.resolve_mem_field(expr_id)
                    && let Some(obj) = self.lower_expr(base_ast)?
                {
                    let w = self.type_slots(&self.expr_type(expr_id)).max(1);
                    let out = (0..w)
                        .map(|i| self.emit_mem_load(obj, off + i, is_arena, IrType::I64))
                        .collect();
                    return Ok(Some(out));
                }
                Ok(None)
            }
            AstNode::StructLit {
                fields,
                ..
            } => {
                let id = match self.expr_type(expr_id) {
                    Type::Struct(id) | Type::ArenaStruct(id) => id,
                    _ => return Ok(None),
                };
                let Some(s) = self.checked.get_struct(id) else {
                    return Ok(None);
                };
                let field_defs: Vec<(String, Type, usize)> = {
                    let mut off = 0usize;
                    s.fields
                        .iter()
                        .map(|f| {
                            let cur = off;
                            off += self.type_slots(&f.ty).max(1) as usize;
                            (f.name.clone(), f.ty.clone(), cur)
                        })
                        .collect()
                };
                let total_slots = self.type_slots(&Type::Struct(id)) as usize;
                let mut vals: Vec<Option<ValId>> = vec![None; total_slots];
                for &fid in self.module.arena.slice(fields) {
                    let AstNode::StructLitField {
                        name,
                        value,
                    } = *self.module.arena.get(fid)
                    else {
                        return Ok(None);
                    };
                    let fname = self.module.interner.resolve(name);
                    let Some((_, fty, off)) = field_defs.iter().find(|(n, _, _)| n == fname) else {
                        return Ok(None);
                    };
                    let Some(fvals) = self.lower_any_vals(value, fty)? else {
                        return Ok(None);
                    };
                    for (i, v) in fvals.into_iter().enumerate() {
                        vals[*off + i] = Some(v);
                    }
                }
                for (_, fty, off) in &field_defs {
                    if vals[*off].is_none() {
                        for (i, v) in self.emit_default_vals(fty)?.into_iter().enumerate() {
                            vals[*off + i] = Some(v);
                        }
                    }
                }
                Ok(Some(vals.into_iter().map(|v| v.unwrap()).collect()))
            }
            AstNode::Call {
                callee,
                args,
                trailing_block: None,
            } => {
                // `m.get(k)` -> Optional<V> (`[tag, val_slots...]`)
                if let AstNode::FieldAccess {
                    object,
                    field,
                } = *self.module.arena.get(callee)
                    && self.module.interner.resolve(field) == "get"
                    && let Type::Map(key_ty, val_ty) = self.expr_type(object)
                    && let [arg] = self.module.arena.slice(args)
                    && let AstNode::CallArg {
                        value: key_ast,
                        ..
                    } = *self.module.arena.get(*arg)
                {
                    let Some(map) = self.lower_expr(object)? else {
                        return Ok(None);
                    };
                    let Some(kvals) = self.lower_any_vals(key_ast, &key_ty)? else {
                        return Ok(None);
                    };
                    let key_w = self.type_slots(&key_ty);
                    let val_w = self.type_slots(&val_ty).max(1) as usize;
                    let idx = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::MapFind {
                                map,
                                key_vals: kvals,
                                is_str: *key_ty == Type::Str,
                            },
                        )
                        .1
                        .unwrap();
                    let neg1 = self.emit_const_i64(-1);
                    let missing = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::Bool),
                            InstOp::Cmp {
                                op: CmpOp::Eq,
                                lhs: idx,
                                rhs: neg1,
                            },
                        )
                        .1
                        .unwrap();
                    let miss_bb = self.func.new_block();
                    let hit_bb = self.func.new_block();
                    let merge_bb = self.func.new_block();
                    self.func.set_term(
                        self.cur_bb,
                        Terminator::Branch {
                            cond: missing,
                            then_bb: miss_bb,
                            then_args: Vec::new(),
                            else_bb: hit_bb,
                            else_args: Vec::new(),
                        },
                    );
                    let mut miss_args = Vec::with_capacity(1 + val_w);
                    for _ in 0..1 + val_w {
                        miss_args.push(
                            self.func
                                .push_inst(miss_bb, Some(IrType::I64), InstOp::ConstI64(0))
                                .1
                                .unwrap(),
                        );
                    }
                    self.func.set_term(
                        miss_bb,
                        Terminator::Jump {
                            target: merge_bb,
                            args: miss_args,
                        },
                    );
                    let one = self
                        .func
                        .push_inst(hit_bb, Some(IrType::I64), InstOp::ConstI64(1))
                        .1
                        .unwrap();
                    let mut extra_dsts = Vec::with_capacity(val_w.saturating_sub(1));
                    for _ in 1..val_w {
                        extra_dsts.push(self.func.new_val(IrType::I64, DEF_PARAM));
                    }
                    let (iid, Some(first)) = self.func.push_inst(
                        hit_bb,
                        Some(IrType::I64),
                        InstOp::ArrayLoad {
                            arr: map,
                            slice_meta: None,
                            idx,
                            offset: key_w,
                            extra_dsts: extra_dsts.clone(),
                        },
                    ) else {
                        return Ok(None);
                    };
                    for &d in &extra_dsts {
                        self.func.val_defs[d.0 as usize] = iid;
                    }
                    let mut hit_args = vec![one, first];
                    hit_args.extend(extra_dsts);
                    self.func.set_term(
                        hit_bb,
                        Terminator::Jump {
                            target: merge_bb,
                            args: hit_args,
                        },
                    );
                    let mut out = Vec::with_capacity(1 + val_w);
                    for _ in 0..1 + val_w {
                        out.push(self.func.add_block_param(merge_bb, IrType::I64));
                    }
                    self.cur_bb = merge_bb;
                    return Ok(Some(out));
                }
                if let Some(&target_fn) = self.checked.call_targets.get(&(self.mod_id, expr_id))
                    && let Some(host_name) = host_import_name(self.graph, self.checked, target_fn)
                {
                    let finfo = self.checked.functions[target_fn.0].clone();
                    if !matches!(finfo.ret, Type::Str) {
                        return Ok(None);
                    }
                    let Some(arg_vals) = self.lower_call_args(&finfo, callee, args)? else {
                        return Ok(None);
                    };
                    let extra_ret = self.func.new_val(IrType::I64, DEF_PARAM);
                    let (iid, Some(first_val)) = self.func.push_inst(
                        self.cur_bb,
                        Some(IrType::I64),
                        InstOp::CallHost {
                            name: host_name,
                            args: arg_vals,
                            extra_ret: Some(extra_ret),
                        },
                    ) else {
                        return Ok(None);
                    };
                    self.func.val_defs[extra_ret.0 as usize] = iid;
                    return Ok(Some(vec![first_val, extra_ret]));
                }
                if let Some(vs) = self.try_inline_leaf_call_struct(expr_id, callee, args)? {
                    return Ok(Some(vs));
                }
                let Some(&target_fn) = self.checked.call_targets.get(&(self.mod_id, expr_id))
                else {
                    return Ok(None);
                };
                let finfo = self.checked.functions[target_fn.0].clone();
                let ret_slots = self.type_slots(&finfo.ret);
                if ret_slots <= 1 {
                    return Ok(None);
                }
                let Some(arg_vals) = self.lower_call_args(&finfo, callee, args)? else {
                    return Ok(None);
                };
                let mut extra_rets = Vec::with_capacity((ret_slots - 1) as usize);
                for _ in 1..ret_slots {
                    extra_rets.push(self.func.new_val(IrType::I64, DEF_PARAM));
                }
                let first_ty = IrType::I64;
                let (iid, Some(first_val)) = self.func.push_inst(
                    self.cur_bb,
                    Some(first_ty),
                    InstOp::Call {
                        callee: finfo.id,
                        args: arg_vals,
                        extra_rets: extra_rets.clone(),
                    },
                ) else {
                    return Ok(None);
                };
                for &er in &extra_rets {
                    self.func.val_defs[er.0 as usize] = iid;
                }
                let mut out = Vec::with_capacity(ret_slots as usize);
                out.push(first_val);
                out.extend(extra_rets);
                Ok(Some(out))
            }
            AstNode::ArrayLit {
                elems,
            } => {
                let Type::Slice(elem) = self.expr_type(expr_id) else {
                    return Ok(None);
                };
                let Some(et) = lower_type(self.checked, &elem) else {
                    return Ok(None);
                };
                let (arc_mask, str_mask) = self.type_drop_masks(&elem)?;
                let arr = self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(IrType::ArcHandle),
                        InstOp::ArrayNew {
                            elem_slots: et.slots().max(1),
                            arc_mask,
                            str_mask,
                        },
                    )
                    .1
                    .unwrap();
                for &eid in self.module.arena.slice(elems) {
                    let Some(vals) = self.lower_any_vals(eid, &elem)? else {
                        return Ok(None);
                    };
                    self.emit_str_retains(&elem, &vals);
                    self.func.push_inst(
                        self.cur_bb,
                        None,
                        InstOp::ArrayPush {
                            arr,
                            vals,
                        },
                    );
                }
                let out_meta = self.func.new_val(IrType::I64, DEF_PARAM);
                let (iid, Some(out_arr)) = self.func.push_inst(
                    self.cur_bb,
                    Some(IrType::I64),
                    InstOp::ArraySlice {
                        arr,
                        slice_meta: None,
                        lo: None,
                        hi: None,
                        flags: 4,
                        out_meta,
                    },
                ) else {
                    return Ok(None);
                };
                self.func.val_defs[out_meta.0 as usize] = iid;
                Ok(Some(vec![out_arr, out_meta]))
            }
            AstNode::Index {
                object,
                index,
            } => {
                // Slice creation (`a[lo..hi]`, `a[lo..=hi]`, `a[..]`)
                let slice_flags = match *self.module.arena.get(index) {
                    AstNode::FullRange => Some((4u8, None)),
                    AstNode::Binary {
                        op: BinOp::Range,
                        lhs,
                        rhs,
                    } => Some((0u8, Some((lhs, rhs)))),
                    AstNode::Binary {
                        op: BinOp::RangeInclusive,
                        lhs,
                        rhs,
                    } => Some((2u8, Some((lhs, rhs)))),
                    _ => None,
                };
                if let Some((base_flags, bounds)) = slice_flags {
                    let obj_ty = self.expr_type(object);
                    let (arr, slice_meta, is_slice) = match obj_ty {
                        Type::DynArray(_) => {
                            let Some(a) = self.lower_expr(object)? else {
                                return Ok(None);
                            };
                            (a, None, false)
                        }
                        Type::Slice(_) => {
                            let Some(vs) = self.lower_struct_expr(object)? else {
                                return Ok(None);
                            };
                            (vs[0], Some(vs[1]), true)
                        }
                        _ => return Ok(None),
                    };
                    let (lo, hi) = if let Some((l_ast, h_ast)) = bounds {
                        if !self.expr_type(l_ast).is_int() || !self.expr_type(h_ast).is_int() {
                            return Err("array indices and slice endpoints must be integers".into());
                        }
                        let (Some(l), Some(h)) = (self.lower_expr(l_ast)?, self.lower_expr(h_ast)?)
                        else {
                            return Ok(None);
                        };
                        (Some(l), Some(h))
                    } else {
                        (None, None)
                    };
                    let out_meta = self.func.new_val(IrType::I64, DEF_PARAM);
                    let (iid, Some(out_arr)) = self.func.push_inst(
                        self.cur_bb,
                        Some(IrType::ArcHandle),
                        InstOp::ArraySlice {
                            arr,
                            slice_meta,
                            lo,
                            hi,
                            flags: base_flags | u8::from(is_slice),
                            out_meta,
                        },
                    ) else {
                        return Ok(None);
                    };
                    self.func.val_defs[out_meta.0 as usize] = iid;
                    return Ok(Some(vec![out_arr, out_meta]));
                }
                let (elem, arr, slice_meta) = match self.expr_type(object) {
                    Type::DynArray(elem) => {
                        let Some(a) = self.lower_expr(object)? else {
                            return Ok(None);
                        };
                        (*elem, a, None)
                    }
                    Type::Slice(elem) => {
                        let Some(vs) = self.lower_struct_expr(object)? else {
                            return Ok(None);
                        };
                        (*elem, vs[0], Some(vs[1]))
                    }
                    _ => return Ok(None),
                };
                if !self.expr_type(index).is_int() {
                    return Err("array indices and slice endpoints must be integers".into());
                }
                let slots = self.type_slots(&elem);
                if slots <= 1 && !matches!(elem, Type::Struct(_)) {
                    return Ok(None);
                }
                let Some(idx) = self.lower_expr(index)? else {
                    return Ok(None);
                };
                if slice_meta.is_some() || !matches!(elem, Type::Struct(_)) {
                    let mut extra_dsts = Vec::with_capacity(slots.saturating_sub(1) as usize);
                    for _ in 1..slots {
                        extra_dsts.push(self.func.new_val(IrType::I64, DEF_PARAM));
                    }
                    let (iid, Some(first)) = self.func.push_inst(
                        self.cur_bb,
                        Some(IrType::I64),
                        InstOp::ArrayLoad {
                            arr,
                            slice_meta,
                            idx,
                            offset: 0,
                            extra_dsts: extra_dsts.clone(),
                        },
                    ) else {
                        return Ok(None);
                    };
                    for &d in &extra_dsts {
                        self.func.val_defs[d.0 as usize] = iid;
                    }
                    let mut vals = vec![first];
                    vals.extend(extra_dsts);
                    return Ok(Some(vals));
                }
                let Type::Struct(id) = elem else {
                    unreachable!()
                };
                let Some(s) = self.checked.get_struct(id) else {
                    return Ok(None);
                };
                let ptr = self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(IrType::Ptr),
                        InstOp::ElemAddr {
                            arr,
                            idx,
                            stride_slots: slots,
                        },
                    )
                    .1
                    .unwrap();
                let mut vals = Vec::with_capacity(slots as usize);
                for off in 0..slots {
                    let ft =
                        lower_type(self.checked, &s.fields[off as usize].ty).unwrap_or(IrType::I64);
                    let v = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(ft),
                            InstOp::LoadOff {
                                ptr,
                                slot_off: off,
                            },
                        )
                        .1
                        .unwrap();
                    vals.push(v);
                }
                Ok(Some(vals))
            }
            _ => Ok(None),
        }
    }

    fn lower_stmt(&mut self, stmt_id: AstId) -> Result<bool, String> {
        self.set_span(self.module.arena.span(stmt_id));
        if self.terminated {
            return Ok(true);
        }
        match *self.module.arena.get(stmt_id) {
            AstNode::Block {
                stmts,
            } => {
                let outer_keys: HashSet<String> = self.env.keys().cloned().collect();
                for &sid in self.module.arena.slice(stmts) {
                    if !self.lower_stmt(sid)? {
                        return Ok(false);
                    }
                    if self.terminated {
                        break;
                    }
                }
                self.env.retain(|k, _| outer_keys.contains(k));
                Ok(true)
            }
            AstNode::VarDecl {
                name,
                init,
                ..
            } => {
                let vname = self.module.interner.resolve(name).to_string();
                let ty = self.expr_type(stmt_id);
                let Some(ir_ty) = lower_type(self.checked, &ty) else {
                    return Ok(false);
                };
                if ir_ty.slots() > 1 || matches!(ty, Type::Struct(_)) {
                    let vs = if let Some(iid) = init {
                        if let Some(vs) = self.lower_struct_expr(iid)? {
                            vs
                        } else if let Type::Optional(_) = &ty
                            && let Some(v) = self.lower_expr(iid)?
                        {
                            let one = self.emit_const_i64(1);
                            vec![one, v]
                        } else {
                            return Ok(false);
                        }
                    } else {
                        self.emit_default_vals(&ty)?
                    };
                    self.env.insert(vname, EnvVal::Struct(vs));
                    return Ok(true);
                }
                let val = if let Some(iid) = init
                    && !(matches!(self.module.arena.get(iid), AstNode::NilLit)
                        && self.has_eager_default(&ty))
                {
                    let Some(v) = self.lower_expr(iid)? else {
                        return Ok(false);
                    };
                    v
                } else {
                    self.emit_default_vals(&ty)?[0]
                };
                self.env.insert(vname, EnvVal::Scalar(val));
                Ok(true)
            }
            AstNode::Assign {
                target,
                op,
                value,
            } => match *self.module.arena.get(target) {
                AstNode::Ident(sym) => {
                    let name = self.module.interner.resolve(sym).to_string();
                    if op == AssignOp::Assign
                        && matches!(self.env.get(&name), Some(EnvVal::Struct(_)))
                    {
                        let Some(vs) = self.lower_struct_expr(value)? else {
                            return Ok(false);
                        };
                        self.env.insert(name, EnvVal::Struct(vs));
                        return Ok(true);
                    }
                    let Some(rhs) = self.lower_expr(value)? else {
                        return Ok(false);
                    };
                    let new_val = if op == AssignOp::Assign {
                        rhs
                    } else {
                        let Some(lhs) = self.env.get(&name).and_then(EnvVal::as_scalar) else {
                            return Ok(false);
                        };
                        let ty = self.expr_type(target);
                        let Some(ir_ty) = lower_type(self.checked, &ty) else {
                            return Ok(false);
                        };
                        self.emit_assign_binop(op, lhs, rhs, &ty, ir_ty)
                    };
                    self.env.insert(name, EnvVal::Scalar(new_val));
                    Ok(true)
                }
                AstNode::FieldAccess {
                    object,
                    field,
                } => {
                    if let Some((base_ast, off, is_arena)) = self.resolve_mem_field(target) {
                        let Some(obj) = self.lower_expr(base_ast)? else {
                            return Ok(false);
                        };
                        let ty = self.expr_type(target);
                        if op == AssignOp::Assign && self.type_slots(&ty) > 1 {
                            let Some(vals) = self.lower_any_vals(value, &ty)? else {
                                return Ok(false);
                            };
                            if !is_arena {
                                self.emit_str_retains(&ty, &vals);
                            }
                            for (i, v) in vals.into_iter().enumerate() {
                                self.emit_mem_store(obj, off + i as u8, is_arena, v);
                            }
                            return Ok(true);
                        }
                        let Some(rhs_raw) = self.lower_expr(value)? else {
                            return Ok(false);
                        };
                        let rhs = if op == AssignOp::Assign {
                            rhs_raw
                        } else {
                            let Some(ir_ty) = lower_type(self.checked, &ty) else {
                                return Ok(false);
                            };
                            let lhs = self.emit_mem_load(obj, off, is_arena, ir_ty);
                            self.emit_assign_binop(op, lhs, rhs_raw, &ty, ir_ty)
                        };
                        self.emit_mem_store(obj, off, is_arena, rhs);
                        return Ok(true);
                    }
                    // Field of array/slice element (`a[i].field = x` or `a[i].field += x`)
                    if let AstNode::Index {
                        object: arr_ast,
                        index: idx_ast,
                    } = *self.module.arena.get(object)
                    {
                        let fname = self.module.interner.resolve(field);
                        let elem_ty = self.expr_type(object);
                        let Some((off, slots)) = self.field_offset(&elem_ty, fname) else {
                            return Ok(false);
                        };
                        let Some(idx) = self.lower_expr(idx_ast)? else {
                            return Ok(false);
                        };
                        let Some(rhs_raw) = self.lower_expr(value)? else {
                            return Ok(false);
                        };
                        let fty = self.expr_type(target);
                        let Some(ir_ty) = lower_type(self.checked, &fty) else {
                            return Ok(false);
                        };
                        match self.expr_type(arr_ast) {
                            Type::DynArray(_) => {
                                let Some(arr) = self.lower_expr(arr_ast)? else {
                                    return Ok(false);
                                };
                                let ptr = self
                                    .func
                                    .push_inst(
                                        self.cur_bb,
                                        Some(IrType::Ptr),
                                        InstOp::ElemAddr {
                                            arr,
                                            idx,
                                            stride_slots: slots,
                                        },
                                    )
                                    .1
                                    .unwrap();
                                let rhs = if op == AssignOp::Assign {
                                    rhs_raw
                                } else {
                                    let lhs = self
                                        .func
                                        .push_inst(
                                            self.cur_bb,
                                            Some(ir_ty),
                                            InstOp::LoadOff {
                                                ptr,
                                                slot_off: off,
                                            },
                                        )
                                        .1
                                        .unwrap();
                                    self.func
                                        .push_inst(
                                            self.cur_bb,
                                            Some(ir_ty),
                                            InstOp::BinOp {
                                                op: assign_to_bin(op),
                                                lhs,
                                                rhs: rhs_raw,
                                                is_float: fty.is_float(),
                                                is_unsigned: fty.is_unsigned_int(),
                                            },
                                        )
                                        .1
                                        .unwrap()
                                };
                                self.func.push_inst(
                                    self.cur_bb,
                                    None,
                                    InstOp::StoreOff {
                                        ptr,
                                        slot_off: off,
                                        val: rhs,
                                    },
                                );
                                return Ok(true);
                            }
                            Type::Slice(_) => {
                                let Some(sv) = self.lower_struct_expr(arr_ast)? else {
                                    return Ok(false);
                                };
                                let rhs = if op == AssignOp::Assign {
                                    rhs_raw
                                } else {
                                    let lhs = self
                                        .func
                                        .push_inst(
                                            self.cur_bb,
                                            Some(ir_ty),
                                            InstOp::ArrayLoad {
                                                arr: sv[0],
                                                slice_meta: Some(sv[1]),
                                                idx,
                                                offset: off,
                                                extra_dsts: Vec::new(),
                                            },
                                        )
                                        .1
                                        .unwrap();
                                    self.func
                                        .push_inst(
                                            self.cur_bb,
                                            Some(ir_ty),
                                            InstOp::BinOp {
                                                op: assign_to_bin(op),
                                                lhs,
                                                rhs: rhs_raw,
                                                is_float: fty.is_float(),
                                                is_unsigned: fty.is_unsigned_int(),
                                            },
                                        )
                                        .1
                                        .unwrap()
                                };
                                self.func.push_inst(
                                    self.cur_bb,
                                    None,
                                    InstOp::ArrayStore {
                                        arr: sv[0],
                                        slice_meta: Some(sv[1]),
                                        idx,
                                        offset: off,
                                        vals: vec![rhs],
                                    },
                                );
                                return Ok(true);
                            }
                            _ => return Ok(false),
                        }
                    }
                    let Some((oname, off)) = self.resolve_local_struct_field(target) else {
                        return Ok(false);
                    };
                    let Some(rhs_raw) = self.lower_expr(value)? else {
                        return Ok(false);
                    };
                    let Some(EnvVal::Struct(mut vs)) = self.env.get(&oname).cloned() else {
                        return Ok(false);
                    };
                    if (off as usize) >= vs.len() {
                        return Ok(false);
                    }
                    let rhs = if op == AssignOp::Assign {
                        rhs_raw
                    } else {
                        let ty = self.expr_type(target);
                        let Some(ir_ty) = lower_type(self.checked, &ty) else {
                            return Ok(false);
                        };
                        self.func
                            .push_inst(
                                self.cur_bb,
                                Some(ir_ty),
                                InstOp::BinOp {
                                    op: assign_to_bin(op),
                                    lhs: vs[off as usize],
                                    rhs: rhs_raw,
                                    is_float: ty.is_float(),
                                    is_unsigned: ty.is_unsigned_int(),
                                },
                            )
                            .1
                            .unwrap()
                    };
                    vs[off as usize] = rhs;
                    self.env.insert(oname, EnvVal::Struct(vs));
                    Ok(true)
                }
                AstNode::Index {
                    object,
                    index,
                } if op == AssignOp::Assign => {
                    if let Type::Map(key_ty, val_ty) = self.expr_type(object) {
                        let Some(map) = self.lower_expr(object)? else {
                            return Ok(false);
                        };
                        if key_ty.is_int()
                            && (val_ty.is_int() || val_ty.is_float() || *val_ty == Type::Bool)
                        {
                            let Some(key) = self.lower_expr(index)? else {
                                return Ok(false);
                            };
                            let Some(val) = self.lower_expr(value)? else {
                                return Ok(false);
                            };
                            self.func.push_inst(
                                self.cur_bb,
                                None,
                                InstOp::MapInsert {
                                    map,
                                    key,
                                    val,
                                },
                            );
                            return Ok(true);
                        }
                        let Some(kvals) = self.lower_any_vals(index, &key_ty)? else {
                            return Ok(false);
                        };
                        let Some(vvals) = self.lower_any_vals(value, &val_ty)? else {
                            return Ok(false);
                        };
                        self.emit_general_map_insert(map, &key_ty, kvals, &val_ty, vvals);
                        return Ok(true);
                    }
                    if let Type::Slice(elem) = self.expr_type(object) {
                        if !self.expr_type(index).is_int() {
                            return Err("array indices and slice endpoints must be integers".into());
                        }
                        let Some(sv) = self.lower_struct_expr(object)? else {
                            return Ok(false);
                        };
                        let Some(idx) = self.lower_expr(index)? else {
                            return Ok(false);
                        };
                        let Some(et) = lower_type(self.checked, &elem) else {
                            return Ok(false);
                        };
                        let vals = if et.slots() > 1 {
                            let Some(vs) = self.lower_struct_expr(value)? else {
                                return Ok(false);
                            };
                            vs
                        } else {
                            let Some(v) = self.lower_expr(value)? else {
                                return Ok(false);
                            };
                            vec![v]
                        };
                        self.func.push_inst(
                            self.cur_bb,
                            None,
                            InstOp::ArrayStore {
                                arr: sv[0],
                                slice_meta: Some(sv[1]),
                                idx,
                                offset: 0,
                                vals,
                            },
                        );
                        return Ok(true);
                    }
                    let Type::DynArray(elem) = self.expr_type(object) else {
                        return Ok(false);
                    };
                    let Some(et) = lower_type(self.checked, &elem) else {
                        return Ok(false);
                    };
                    let Some(arr) = self.lower_expr(object)? else {
                        return Ok(false);
                    };
                    let Some(idx) = self.lower_expr(index)? else {
                        return Ok(false);
                    };
                    if et.slots() == 1 {
                        let actual = self.expr_type(value);
                        if actual != *elem
                            && !(actual.is_int() && elem.is_int())
                            && !(actual.is_float() && elem.is_float())
                        {
                            return Err(format!(
                                "expected `{elem}`, found `{actual}` in bytecode expression"
                            ));
                        }
                        let Some(rhs) = self.lower_expr(value)? else {
                            return Ok(false);
                        };
                        self.func.push_inst(
                            self.cur_bb,
                            None,
                            InstOp::ArrSet1 {
                                arr,
                                idx,
                                val: rhs,
                            },
                        );
                        return Ok(true);
                    }
                    let slots = et.slots();
                    // Direct element-to-element struct copy (`a[i] = a[parent]`) -> ElemAddr + CopySlots.
                    if let AstNode::Index {
                        object: src_obj_ast,
                        index: src_idx_ast,
                    } = *self.module.arena.get(value)
                    {
                        let Some(src_arr) = self.lower_expr(src_obj_ast)? else {
                            return Ok(false);
                        };
                        let Some(src_idx) = self.lower_expr(src_idx_ast)? else {
                            return Ok(false);
                        };
                        let dst_ptr = self
                            .func
                            .push_inst(
                                self.cur_bb,
                                Some(IrType::Ptr),
                                InstOp::ElemAddr {
                                    arr,
                                    idx,
                                    stride_slots: slots,
                                },
                            )
                            .1
                            .unwrap();
                        let src_ptr = self
                            .func
                            .push_inst(
                                self.cur_bb,
                                Some(IrType::Ptr),
                                InstOp::ElemAddr {
                                    arr: src_arr,
                                    idx: src_idx,
                                    stride_slots: slots,
                                },
                            )
                            .1
                            .unwrap();
                        self.func.push_inst(
                            self.cur_bb,
                            None,
                            InstOp::CopySlots {
                                dst_ptr,
                                src_ptr,
                                n_slots: slots,
                            },
                        );
                        return Ok(true);
                    }
                    // Store scalarized struct (`a[i] = item`) -> ElemAddr + StoreOffs.
                    let Some(vs) = self.lower_struct_expr(value)? else {
                        return Ok(false);
                    };
                    let ptr = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::Ptr),
                            InstOp::ElemAddr {
                                arr,
                                idx,
                                stride_slots: slots,
                            },
                        )
                        .1
                        .unwrap();
                    for (off, v) in vs.into_iter().enumerate() {
                        self.func.push_inst(
                            self.cur_bb,
                            None,
                            InstOp::StoreOff {
                                ptr,
                                slot_off: off as u8,
                                val: v,
                            },
                        );
                    }
                    Ok(true)
                }
                AstNode::Index {
                    object,
                    index,
                } => {
                    // Compound assignment on scalar array/slice element (`a[i] += x`)
                    let Some(rhs_raw) = self.lower_expr(value)? else {
                        return Ok(false);
                    };
                    let ty = self.expr_type(target);
                    let Some(ir_ty) = lower_type(self.checked, &ty) else {
                        return Ok(false);
                    };
                    let Some(idx) = self.lower_expr(index)? else {
                        return Ok(false);
                    };
                    match self.expr_type(object) {
                        Type::DynArray(_) => {
                            let Some(arr) = self.lower_expr(object)? else {
                                return Ok(false);
                            };
                            let lhs = self
                                .func
                                .push_inst(
                                    self.cur_bb,
                                    Some(ir_ty),
                                    InstOp::ArrGet1 {
                                        arr,
                                        idx,
                                    },
                                )
                                .1
                                .unwrap();
                            let rhs = self
                                .func
                                .push_inst(
                                    self.cur_bb,
                                    Some(ir_ty),
                                    InstOp::BinOp {
                                        op: assign_to_bin(op),
                                        lhs,
                                        rhs: rhs_raw,
                                        is_float: ty.is_float(),
                                        is_unsigned: ty.is_unsigned_int(),
                                    },
                                )
                                .1
                                .unwrap();
                            self.func.push_inst(
                                self.cur_bb,
                                None,
                                InstOp::ArrSet1 {
                                    arr,
                                    idx,
                                    val: rhs,
                                },
                            );
                            Ok(true)
                        }
                        Type::Slice(_) => {
                            let Some(sv) = self.lower_struct_expr(object)? else {
                                return Ok(false);
                            };
                            let lhs = self
                                .func
                                .push_inst(
                                    self.cur_bb,
                                    Some(ir_ty),
                                    InstOp::ArrayLoad {
                                        arr: sv[0],
                                        slice_meta: Some(sv[1]),
                                        idx,
                                        offset: 0,
                                        extra_dsts: Vec::new(),
                                    },
                                )
                                .1
                                .unwrap();
                            let rhs = self
                                .func
                                .push_inst(
                                    self.cur_bb,
                                    Some(ir_ty),
                                    InstOp::BinOp {
                                        op: assign_to_bin(op),
                                        lhs,
                                        rhs: rhs_raw,
                                        is_float: ty.is_float(),
                                        is_unsigned: ty.is_unsigned_int(),
                                    },
                                )
                                .1
                                .unwrap();
                            self.func.push_inst(
                                self.cur_bb,
                                None,
                                InstOp::ArrayStore {
                                    arr: sv[0],
                                    slice_meta: Some(sv[1]),
                                    idx,
                                    offset: 0,
                                    vals: vec![rhs],
                                },
                            );
                            Ok(true)
                        }
                        _ => Ok(false),
                    }
                }
                _ => Err(format!(
                    "unsupported assignment target {:?}",
                    self.module.arena.get(target)
                )),
            },
            AstNode::Return {
                value,
            } => {
                let vals = if let Some(vid) = value {
                    if let Some(vs) = self.lower_struct_expr(vid)? {
                        vs
                    } else if let Some(v) = self.lower_expr(vid)? {
                        vec![v]
                    } else {
                        return Ok(false);
                    }
                } else {
                    vec![self.emit_const_i64(0)]
                };
                self.func.set_term(
                    self.cur_bb,
                    Terminator::Return {
                        vals,
                    },
                );
                self.terminated = true;
                Ok(true)
            }
            AstNode::If {
                cond,
                capture,
                then_branch,
                else_branch,
            } => {
                let pre_env = self.env.clone();
                let (cond_val, cap_binding) = if let Some(cap_sym) = capture {
                    let Type::Optional(inner) = self.expr_type(cond) else {
                        return Err("if capture requires an optional value".into());
                    };
                    let Some(vs) = self.lower_struct_expr(cond)? else {
                        return Ok(false);
                    };
                    let cap_name = self.module.interner.resolve(cap_sym).to_string();
                    let cap_val = if self.type_slots(&inner) <= 1 && vs.len() == 2 {
                        EnvVal::Scalar(vs[1])
                    } else {
                        EnvVal::Struct(vs[1..].to_vec())
                    };
                    (vs[0], Some((cap_name, cap_val)))
                } else {
                    let Some(cv) = self.lower_expr(cond)? else {
                        return Ok(false);
                    };
                    (cv, None)
                };
                let then_bb = self.func.new_block();
                let else_bb = self.func.new_block();
                let merge_bb = self.func.new_block();

                self.func.set_term(
                    self.cur_bb,
                    Terminator::Branch {
                        cond: cond_val,
                        then_bb,
                        then_args: Vec::new(),
                        else_bb,
                        else_args: Vec::new(),
                    },
                );

                // Lower then
                self.cur_bb = then_bb;
                self.terminated = false;
                if let Some((cname, cval)) = cap_binding {
                    self.env.insert(cname, cval);
                }
                if !self.lower_stmt(then_branch)? {
                    return Ok(false);
                }
                let then_end = self.cur_bb;
                let then_term = self.terminated;
                let then_env = self.env.clone();

                // Lower else
                self.cur_bb = else_bb;
                self.env = pre_env.clone();
                self.terminated = false;
                if let Some(eb) = else_branch {
                    if !self.lower_stmt(eb)? {
                        return Ok(false);
                    }
                }
                let else_end = self.cur_bb;
                let else_term = self.terminated;
                let else_env = self.env.clone();

                if then_term && else_term {
                    self.terminated = true;
                    return Ok(true);
                }

                let mut mutated_keys: Vec<String> = pre_env
                    .keys()
                    .filter(|k| then_env.get(*k) != else_env.get(*k))
                    .cloned()
                    .collect();
                mutated_keys.sort();

                let mut then_args = Vec::new();
                let mut else_args = Vec::new();
                let mut merged_env = pre_env;

                for k in mutated_keys {
                    match (&then_env[&k], &else_env[&k]) {
                        (EnvVal::Scalar(tv), EnvVal::Scalar(ev)) => {
                            let ty = self.func.val_types[tv.0 as usize];
                            let p = self.func.add_block_param(merge_bb, ty);
                            then_args.push(*tv);
                            else_args.push(*ev);
                            merged_env.insert(k, EnvVal::Scalar(p));
                        }
                        (EnvVal::Struct(tvs), EnvVal::Struct(evs)) if tvs.len() == evs.len() => {
                            let mut ps = Vec::with_capacity(tvs.len());
                            for (&tv, &ev) in tvs.iter().zip(evs.iter()) {
                                let ty = self.func.val_types[tv.0 as usize];
                                ps.push(self.func.add_block_param(merge_bb, ty));
                                then_args.push(tv);
                                else_args.push(ev);
                            }
                            merged_env.insert(k, EnvVal::Struct(ps));
                        }
                        _ => return Ok(false),
                    }
                }

                if !then_term {
                    self.func.set_term(
                        then_end,
                        Terminator::Jump {
                            target: merge_bb,
                            args: then_args,
                        },
                    );
                }
                if !else_term {
                    self.func.set_term(
                        else_end,
                        Terminator::Jump {
                            target: merge_bb,
                            args: else_args,
                        },
                    );
                }

                self.cur_bb = merge_bb;
                self.env = merged_env;
                self.terminated = false;
                Ok(true)
            }
            AstNode::While {
                cond,
                body,
            } => {
                // Find all outer variables mutated inside the loop body.
                let mut mutated = HashSet::new();
                self.collect_assigned_vars(body, &mut mutated);
                let mut loop_vars: Vec<String> =
                    mutated.into_iter().filter(|k| self.env.contains_key(k)).collect();
                loop_vars.sort();

                // Dedicated preheader block (enables LICM/BCE hoisting).
                let preheader_bb = self.func.new_block();
                let header_bb = self.func.new_block();
                let body_bb = self.func.new_block();
                let exit_bb = self.func.new_block();

                self.func.set_term(
                    self.cur_bb,
                    Terminator::Jump {
                        target: preheader_bb,
                        args: Vec::new(),
                    },
                );

                let mut init_args = Vec::new();
                for k in &loop_vars {
                    match &self.env[k] {
                        EnvVal::Scalar(v) => init_args.push(*v),
                        EnvVal::Struct(vs) => init_args.extend_from_slice(vs),
                    }
                }
                self.func.set_term(
                    preheader_bb,
                    Terminator::Jump {
                        target: header_bb,
                        args: init_args,
                    },
                );

                // Bind block params at header_bb (flattening EnvVal::Struct into scalar params).
                let mut header_env = self.env.clone();
                let mut exit_env_vals = Vec::with_capacity(loop_vars.len());
                for k in &loop_vars {
                    match &self.env[k] {
                        EnvVal::Scalar(v) => {
                            let ty = self.func.val_types[v.0 as usize];
                            let hp = self.func.add_block_param(header_bb, ty);
                            header_env.insert(k.clone(), EnvVal::Scalar(hp));
                            let ep = self.func.add_block_param(exit_bb, ty);
                            exit_env_vals.push(EnvVal::Scalar(ep));
                        }
                        EnvVal::Struct(vs) => {
                            let mut hps = Vec::with_capacity(vs.len());
                            let mut eps = Vec::with_capacity(vs.len());
                            for &v in vs {
                                let ty = self.func.val_types[v.0 as usize];
                                hps.push(self.func.add_block_param(header_bb, ty));
                                eps.push(self.func.add_block_param(exit_bb, ty));
                            }
                            header_env.insert(k.clone(), EnvVal::Struct(hps));
                            exit_env_vals.push(EnvVal::Struct(eps));
                        }
                    }
                }

                let flatten_vars = |env: &HashMap<String, EnvVal>, vars: &[String]| -> Vec<ValId> {
                    let mut out = Vec::new();
                    for k in vars {
                        match &env[k] {
                            EnvVal::Scalar(v) => out.push(*v),
                            EnvVal::Struct(vs) => out.extend_from_slice(vs),
                        }
                    }
                    out
                };

                self.cur_bb = header_bb;
                self.env = header_env.clone();
                self.terminated = false;
                let Some(cond_val) = self.lower_expr(cond)? else {
                    return Ok(false);
                };
                let exit_args = flatten_vars(&self.env, &loop_vars);
                self.func.set_term(
                    self.cur_bb,
                    Terminator::Branch {
                        cond: cond_val,
                        then_bb: body_bb,
                        then_args: Vec::new(),
                        else_bb: exit_bb,
                        else_args: exit_args,
                    },
                );

                self.loops.push(LoopInfo {
                    header_bb,
                    exit_bb,
                    loop_vars: loop_vars.clone(),
                });
                self.cur_bb = body_bb;
                self.terminated = false;
                if !self.lower_stmt(body)? {
                    return Ok(false);
                }
                self.loops.pop();

                if !self.terminated {
                    let back_args = flatten_vars(&self.env, &loop_vars);
                    self.func.set_term(
                        self.cur_bb,
                        Terminator::Jump {
                            target: header_bb,
                            args: back_args,
                        },
                    );
                }

                self.cur_bb = exit_bb;
                self.terminated = false;
                for (k, ev) in loop_vars.into_iter().zip(exit_env_vals) {
                    self.env.insert(k, ev);
                }
                Ok(true)
            }
            AstNode::For {
                binding,
                index,
                iter,
                body,
            } => {
                // Range loop (`for i in lo..hi` or `for i in lo..=hi`)
                if index.is_none()
                    && let AstNode::Binary {
                        op: op @ (BinOp::Range | BinOp::RangeInclusive),
                        lhs,
                        rhs,
                    } = *self.module.arena.get(iter)
                {
                    let Some(start_val) = self.lower_expr(lhs)? else {
                        return Ok(false);
                    };
                    let Some(end_val) = self.lower_expr(rhs)? else {
                        return Ok(false);
                    };
                    let bname = self.module.interner.resolve(binding).to_string();
                    let cmp_op = if op == BinOp::RangeInclusive {
                        CmpOp::LeI64
                    } else {
                        CmpOp::LtI64
                    };
                    return self.lower_counted_for(bname, start_val, end_val, cmp_op, body, None);
                }
                // Array / Slice / Map loop (`for x in arr`, `for i, x in arr`, `for k, v in map`)
                let iter_ty = self.expr_type(iter);
                let (elem_ty, arr_val, slice_meta, map_key) = match iter_ty {
                    Type::DynArray(elem) => {
                        let Some(a) = self.lower_expr(iter)? else {
                            return Ok(false);
                        };
                        (*elem, a, None, None)
                    }
                    Type::Slice(elem) => {
                        let Some(vs) = self.lower_struct_expr(iter)? else {
                            return Ok(false);
                        };
                        (*elem, vs[0], Some(vs[1]), None)
                    }
                    Type::Map(k, v) => {
                        let Some(m) = self.lower_expr(iter)? else {
                            return Ok(false);
                        };
                        (*v, m, None, Some(*k))
                    }
                    _ => return Ok(false),
                };
                let start_val = self.emit_const_i64(0);
                let end_val = self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(IrType::I64),
                        InstOp::ArrayLen {
                            arr: arr_val,
                            slice_meta,
                        },
                    )
                    .1
                    .unwrap();
                let bname = self.module.interner.resolve(binding).to_string();
                let idx_name = index.map(|s| self.module.interner.resolve(s).to_string());
                let iv_name = if map_key.is_some() {
                    "__for_map_idx".to_string()
                } else {
                    idx_name.clone().unwrap_or_else(|| "__for_idx".to_string())
                };
                self.lower_counted_for(
                    iv_name,
                    start_val,
                    end_val,
                    CmpOp::LtI64,
                    body,
                    Some((bname, elem_ty, arr_val, slice_meta, map_key.zip(idx_name))),
                )
            }
            AstNode::Break {
                value: None,
            } => {
                let Some(lp) = self.loops.last() else {
                    return Ok(false);
                };
                let args: Vec<ValId> =
                    lp.loop_vars.iter().map(|k| self.env[k].as_scalar().unwrap()).collect();
                self.func.set_term(
                    self.cur_bb,
                    Terminator::Jump {
                        target: lp.exit_bb,
                        args,
                    },
                );
                self.terminated = true;
                Ok(true)
            }
            AstNode::Continue => {
                let Some(lp) = self.loops.last() else {
                    return Ok(false);
                };
                let args: Vec<ValId> =
                    lp.loop_vars.iter().map(|k| self.env[k].as_scalar().unwrap()).collect();
                self.func.set_term(
                    self.cur_bb,
                    Terminator::Jump {
                        target: lp.header_bb,
                        args,
                    },
                );
                self.terminated = true;
                Ok(true)
            }
            AstNode::Match {
                scrutinee,
                arms,
            } => {
                let scr_ty = self.expr_type(scrutinee);
                if !scr_ty.is_int() && !matches!(scr_ty, Type::Enum(_)) {
                    return Err(format!("unsupported match scrutinee `{scr_ty}`"));
                }
                let Some(scr_val) = self.lower_expr(scrutinee)? else {
                    return Ok(false);
                };
                let pre_env = self.env.clone();
                let merge_bb = self.func.new_block();
                let mut arm_ends: Vec<(BlockId, HashMap<String, EnvVal>)> = Vec::new();
                let mut cur_test_bb = self.cur_bb;

                for &aid in self.module.arena.slice(arms) {
                    let AstNode::MatchArm {
                        pattern,
                        body,
                        guard: None,
                    } = *self.module.arena.get(aid)
                    else {
                        return Err("unsupported match arm".into());
                    };
                    let tag_opt = match *self.module.arena.get(pattern) {
                        AstNode::IntLit(v) => Some(v),
                        AstNode::EnumShorthand {
                            name,
                        } => {
                            let Type::Enum(eid) = scr_ty else {
                                return Err("unsupported match pattern".into());
                            };
                            let vname = self.module.interner.resolve(name);
                            self.checked
                                .get_enum(eid)
                                .and_then(|e| e.variants.iter().find(|v| v.name == vname))
                                .map(|v| i64::from(v.tag))
                        }
                        AstNode::Ident(sym) if self.module.interner.resolve(sym) == "_" => None,
                        ref p => return Err(format!("unsupported match pattern {p:?}")),
                    };
                    let arm_bb = self.func.new_block();
                    let next_bb = self.func.new_block();
                    if let Some(tag) = tag_opt {
                        self.cur_bb = cur_test_bb;
                        let tv = self.emit_const_i64(tag);
                        let eq = self
                            .func
                            .push_inst(
                                cur_test_bb,
                                Some(IrType::Bool),
                                InstOp::Cmp {
                                    op: CmpOp::Eq,
                                    lhs: scr_val,
                                    rhs: tv,
                                },
                            )
                            .1
                            .unwrap();
                        self.func.set_term(
                            cur_test_bb,
                            Terminator::Branch {
                                cond: eq,
                                then_bb: arm_bb,
                                then_args: Vec::new(),
                                else_bb: next_bb,
                                else_args: Vec::new(),
                            },
                        );
                    } else {
                        self.func.set_term(
                            cur_test_bb,
                            Terminator::Jump {
                                target: arm_bb,
                                args: Vec::new(),
                            },
                        );
                    }
                    self.cur_bb = arm_bb;
                    self.env = pre_env.clone();
                    self.terminated = false;
                    if !self.lower_stmt(body)? {
                        return Ok(false);
                    }
                    if !self.terminated {
                        arm_ends.push((self.cur_bb, self.env.clone()));
                    }
                    cur_test_bb = next_bb;
                }
                arm_ends.push((cur_test_bb, pre_env.clone()));

                let mut mutated_keys: Vec<String> = pre_env
                    .keys()
                    .filter(|k| arm_ends.iter().any(|(_, e)| e.get(*k) != pre_env.get(*k)))
                    .cloned()
                    .collect();
                mutated_keys.sort();

                let mut merged_env = pre_env;
                let mut end_args: Vec<Vec<ValId>> = vec![Vec::new(); arm_ends.len()];
                for k in mutated_keys {
                    match &arm_ends[0].1[&k] {
                        EnvVal::Scalar(v0) => {
                            let ty = self.func.val_types[v0.0 as usize];
                            let p = self.func.add_block_param(merge_bb, ty);
                            for (i, (_, e)) in arm_ends.iter().enumerate() {
                                let Some(v) = e[&k].as_scalar() else {
                                    return Ok(false);
                                };
                                end_args[i].push(v);
                            }
                            merged_env.insert(k, EnvVal::Scalar(p));
                        }
                        EnvVal::Struct(vs0) => {
                            let mut ps = Vec::with_capacity(vs0.len());
                            for &v0 in vs0 {
                                let ty = self.func.val_types[v0.0 as usize];
                                ps.push(self.func.add_block_param(merge_bb, ty));
                            }
                            for (i, (_, e)) in arm_ends.iter().enumerate() {
                                let EnvVal::Struct(ref vs) = e[&k] else {
                                    return Ok(false);
                                };
                                end_args[i].extend_from_slice(vs);
                            }
                            merged_env.insert(k, EnvVal::Struct(ps));
                        }
                    }
                }
                for ((bb, _), args) in arm_ends.into_iter().zip(end_args) {
                    self.func.set_term(
                        bb,
                        Terminator::Jump {
                            target: merge_bb,
                            args,
                        },
                    );
                }
                self.cur_bb = merge_bb;
                self.env = merged_env;
                self.terminated = false;
                Ok(true)
            }
            AstNode::ExprStmt {
                expr,
            } => {
                if matches!(
                    *self.module.arena.get(expr),
                    AstNode::If { .. } | AstNode::Match { .. }
                ) {
                    return self.lower_stmt(expr);
                }
                Ok(self.lower_expr(expr)?.is_some())
            }
            _ => Ok(false),
        }
    }

    fn lower_expr(&mut self, expr_id: AstId) -> Result<Option<ValId>, String> {
        self.set_span(self.module.arena.span(expr_id));
        match *self.module.arena.get(expr_id) {
            AstNode::IntLit(v) => Ok(Some(self.emit_const_i64(v))),
            AstNode::FloatLit(v) => Ok(self
                .func
                .push_inst(self.cur_bb, Some(IrType::F64), InstOp::ConstF64(v.to_bits()))
                .1),
            AstNode::BoolLit(b) => {
                Ok(self.func.push_inst(self.cur_bb, Some(IrType::Bool), InstOp::ConstBool(b)).1)
            }
            AstNode::NilLit => {
                let ty = self.expr_type(expr_id);
                if matches!(
                    ty,
                    Type::Rid
                        | Type::RefStruct(_)
                        | Type::ArenaStruct(_)
                        | Type::DynArray(_)
                        | Type::Unknown
                ) {
                    Ok(Some(self.emit_const_i64(0)))
                } else {
                    Ok(None)
                }
            }
            AstNode::EnumShorthand {
                name,
            } => {
                let Type::Enum(eid) = self.expr_type(expr_id) else {
                    return Ok(None);
                };
                let vname = self.module.interner.resolve(name);
                let Some(tag) = self
                    .checked
                    .get_enum(eid)
                    .and_then(|e| e.variants.iter().find(|v| v.name == vname))
                    .map(|v| v.tag)
                else {
                    return Ok(None);
                };
                Ok(Some(self.emit_const_i64(i64::from(tag))))
            }
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                if let Some(v) = self.env.get(name).and_then(EnvVal::as_scalar) {
                    return Ok(Some(v));
                }
                if let Some(cinfo) =
                    self.checked.module_consts.get(&(self.mod_id, name.to_string()))
                {
                    return self.lower_expr(cinfo.init);
                }
                Ok(None)
            }
            AstNode::Cast {
                expr,
                ..
            } => {
                let Some(val) = self.lower_expr(expr)? else {
                    return Ok(None);
                };
                let src_ty = self.expr_type(expr);
                let dst_ty = self.expr_type(expr_id);
                self.lower_scalar_cast(val, &src_ty, &dst_ty)
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                let fname = self.module.interner.resolve(field);
                let obj_ty = self.expr_type(object);
                if let Type::Module(target_mod) = obj_ty
                    && let Some(cinfo) =
                        self.checked.module_consts.get(&(target_mod, fname.to_string()))
                {
                    let saved_mod = self.mod_id;
                    let saved_module = self.module;
                    self.mod_id = target_mod;
                    self.module = self.graph.get(target_mod);
                    let res = self.lower_expr(cinfo.init);
                    self.mod_id = saved_mod;
                    self.module = saved_module;
                    return res;
                }
                if fname == "len" && matches!(obj_ty, Type::DynArray(_) | Type::Map(_, _)) {
                    let Some(arr) = self.lower_expr(object)? else {
                        return Ok(None);
                    };
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::ArrayLen {
                                arr,
                                slice_meta: None,
                            },
                        )
                        .1);
                }
                if fname == "len" && obj_ty == Type::Str {
                    let Some(vs) = self.lower_struct_expr(object)? else {
                        return Ok(None);
                    };
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::StrLen {
                                src: [vs[0], vs[1]],
                            },
                        )
                        .1);
                }
                if fname == "len" && matches!(obj_ty, Type::Slice(_)) {
                    let Some(vs) = self.lower_struct_expr(object)? else {
                        return Ok(None);
                    };
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::ArrayLen {
                                arr: vs[0],
                                slice_meta: Some(vs[1]),
                            },
                        )
                        .1);
                }
                let Some((off, slots)) = self.field_offset(&obj_ty, fname) else {
                    return Ok(None);
                };
                if let Some((base_ast, off, is_arena)) = self.resolve_mem_field(expr_id) {
                    let Some(obj) = self.lower_expr(base_ast)? else {
                        return Ok(None);
                    };
                    let fty =
                        lower_type(self.checked, &self.expr_type(expr_id)).unwrap_or(IrType::I64);
                    let inst_op = if is_arena {
                        InstOp::LoadArenaField {
                            ptr: obj,
                            slot_off: off,
                        }
                    } else {
                        InstOp::LoadField {
                            obj,
                            slot_off: off,
                        }
                    };
                    return Ok(self.func.push_inst(self.cur_bb, Some(fty), inst_op).1);
                }
                // Scalarized local struct field (`item.priority` or `a.p.y`) -> direct ValId (0 instructions!).
                if let Some((oname, full_off)) = self.resolve_local_struct_field(expr_id)
                    && let Some(EnvVal::Struct(vs)) = self.env.get(&oname)
                {
                    return Ok(vs.get(full_off as usize).copied());
                }
                // Array element field (`a[parent].priority`) -> ElemAddr + LoadOff!
                if let AstNode::Index {
                    object: arr_ast,
                    index: idx_ast,
                } = *self.module.arena.get(object)
                    && matches!(self.expr_type(arr_ast), Type::DynArray(_))
                {
                    let Some(arr) = self.lower_expr(arr_ast)? else {
                        return Ok(None);
                    };
                    let Some(idx) = self.lower_expr(idx_ast)? else {
                        return Ok(None);
                    };
                    let ptr = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::Ptr),
                            InstOp::ElemAddr {
                                arr,
                                idx,
                                stride_slots: slots,
                            },
                        )
                        .1
                        .unwrap();
                    let fty =
                        lower_type(self.checked, &self.expr_type(expr_id)).unwrap_or(IrType::I64);
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(fty),
                            InstOp::LoadOff {
                                ptr,
                                slot_off: off,
                            },
                        )
                        .1);
                }
                Ok(None)
            }
            AstNode::Unary {
                op,
                operand,
            } => {
                let Some(val) = self.lower_expr(operand)? else {
                    return Ok(None);
                };
                let ty = self.expr_type(operand);
                let Some(ir_ty) = lower_type(self.checked, &ty) else {
                    return Ok(None);
                };
                let inst_op = match op {
                    UnaryOp::Neg => InstOp::Neg {
                        val,
                        is_float: ty.is_float(),
                    },
                    UnaryOp::BitNot => InstOp::BitNot(val),
                    UnaryOp::Not => InstOp::Not(val),
                };
                Ok(self.func.push_inst(self.cur_bb, Some(ir_ty), inst_op).1)
            }
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => {
                if matches!(op, BinOp::Range | BinOp::RangeInclusive) {
                    return Ok(None);
                }
                if matches!(op, BinOp::And | BinOp::Or) {
                    let Some(l) = self.lower_expr(lhs)? else {
                        return Ok(None);
                    };
                    if self.is_pure_bool_expr(rhs) {
                        let Some(r) = self.lower_expr(rhs)? else {
                            return Ok(None);
                        };
                        let bit = if op == BinOp::And {
                            BinOp::BitAnd
                        } else {
                            BinOp::BitOr
                        };
                        return Ok(self
                            .func
                            .push_inst(
                                self.cur_bb,
                                Some(IrType::Bool),
                                InstOp::BinOp {
                                    op: bit,
                                    lhs: l,
                                    rhs: r,
                                    is_float: false,
                                    is_unsigned: false,
                                },
                            )
                            .1);
                    }
                    let rhs_bb = self.func.new_block();
                    let merge_bb = self.func.new_block();
                    let res_param = self.func.add_block_param(merge_bb, IrType::Bool);
                    if op == BinOp::And {
                        self.func.set_term(
                            self.cur_bb,
                            Terminator::Branch {
                                cond: l,
                                then_bb: rhs_bb,
                                then_args: Vec::new(),
                                else_bb: merge_bb,
                                else_args: vec![l],
                            },
                        );
                    } else {
                        self.func.set_term(
                            self.cur_bb,
                            Terminator::Branch {
                                cond: l,
                                then_bb: merge_bb,
                                then_args: vec![l],
                                else_bb: rhs_bb,
                                else_args: Vec::new(),
                            },
                        );
                    }
                    self.cur_bb = rhs_bb;
                    let Some(r) = self.lower_expr(rhs)? else {
                        return Ok(None);
                    };
                    self.func.set_term(
                        self.cur_bb,
                        Terminator::Jump {
                            target: merge_bb,
                            args: vec![r],
                        },
                    );
                    self.cur_bb = merge_bb;
                    return Ok(Some(res_param));
                }
                if matches!(op, BinOp::Eq | BinOp::Ne) && self.expr_type(lhs) == Type::Str {
                    let (Some(lv), Some(rv)) =
                        (self.lower_struct_expr(lhs)?, self.lower_struct_expr(rhs)?)
                    else {
                        return Ok(None);
                    };
                    let eq = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::Bool),
                            InstOp::CmpEqStr {
                                lhs: [lv[0], lv[1]],
                                rhs: [rv[0], rv[1]],
                            },
                        )
                        .1
                        .unwrap();
                    return Ok(Some(if op == BinOp::Ne {
                        self.func
                            .push_inst(self.cur_bb, Some(IrType::Bool), InstOp::Not(eq))
                            .1
                            .unwrap()
                    } else {
                        eq
                    }));
                }
                let lty = self.expr_type(lhs);
                // Fold `x + imm8` and `x - imm8` into `AddI64Imm` (huge win for `01_int_loop`, `02_fib`, `05_quicksort`).
                if !lty.is_float() && !lty.is_unsigned_int() {
                    if let AstNode::IntLit(k) = *self.module.arena.get(rhs) {
                        let imm_opt = match op {
                            BinOp::Add => i8::try_from(k).ok(),
                            BinOp::Sub => k.checked_neg().and_then(|nk| i8::try_from(nk).ok()),
                            _ => None,
                        };
                        if let Some(imm) = imm_opt {
                            let Some(l) = self.lower_expr(lhs)? else {
                                return Ok(None);
                            };
                            return Ok(self
                                .func
                                .push_inst(
                                    self.cur_bb,
                                    Some(IrType::I64),
                                    InstOp::AddI64Imm {
                                        lhs: l,
                                        imm,
                                    },
                                )
                                .1);
                        }
                    }
                }
                let Some(l) = self.lower_expr(lhs)? else {
                    return Ok(None);
                };
                let Some(r) = self.lower_expr(rhs)? else {
                    return Ok(None);
                };
                let rty = self.expr_type(rhs);
                let is_unsigned = lty.is_unsigned_int() || rty.is_unsigned_int();
                if let Some((cmp, cl, cr)) = to_cmp_op(op, lty.is_float(), is_unsigned, l, r) {
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::Bool),
                            InstOp::Cmp {
                                op: cmp,
                                lhs: cl,
                                rhs: cr,
                            },
                        )
                        .1);
                }
                let Some(ir_ty) = lower_type(self.checked, &lty) else {
                    return Ok(None);
                };
                Ok(self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(ir_ty),
                        InstOp::BinOp {
                            op,
                            lhs: l,
                            rhs: r,
                            is_float: lty.is_float(),
                            is_unsigned,
                        },
                    )
                    .1)
            }
            AstNode::Index {
                object,
                index,
            } => {
                if matches!(
                    *self.module.arena.get(index),
                    AstNode::FullRange
                        | AstNode::Binary {
                            op: BinOp::Range | BinOp::RangeInclusive,
                            ..
                        }
                ) {
                    return Ok(None);
                }
                if let Type::Map(key_ty, val_ty) = self.expr_type(object) {
                    let Some(map) = self.lower_expr(object)? else {
                        return Ok(None);
                    };
                    if key_ty.is_int()
                        && (val_ty.is_int() || val_ty.is_float() || *val_ty == Type::Bool)
                    {
                        let Some(key) = self.lower_expr(index)? else {
                            return Ok(None);
                        };
                        let Some(vt) = lower_type(self.checked, &val_ty) else {
                            return Ok(None);
                        };
                        let found_val = self.func.new_val(IrType::Bool, DEF_PARAM);
                        let (iid, res) = self.func.push_inst(
                            self.cur_bb,
                            Some(vt),
                            InstOp::MapGet {
                                map,
                                key,
                                found_val,
                            },
                        );
                        self.func.val_defs[found_val.0 as usize] = iid;
                        return Ok(res);
                    }
                    let Some(kvals) = self.lower_any_vals(index, &key_ty)? else {
                        return Ok(None);
                    };
                    let key_w = self.type_slots(&key_ty);
                    let idx = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::MapFind {
                                map,
                                key_vals: kvals,
                                is_str: *key_ty == Type::Str,
                            },
                        )
                        .1
                        .unwrap();
                    let vt = lower_type(self.checked, &val_ty).unwrap_or(IrType::I64);
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(vt),
                            InstOp::ArrayLoad {
                                arr: map,
                                slice_meta: None,
                                idx,
                                offset: key_w,
                                extra_dsts: Vec::new(),
                            },
                        )
                        .1);
                }
                if let Type::Slice(elem) = self.expr_type(object) {
                    if !self.expr_type(index).is_int() {
                        return Err("array indices and slice endpoints must be integers".into());
                    }
                    let Some(sv) = self.lower_struct_expr(object)? else {
                        return Ok(None);
                    };
                    let Some(idx) = self.lower_expr(index)? else {
                        return Ok(None);
                    };
                    let Some(et) = lower_type(self.checked, &elem) else {
                        return Ok(None);
                    };
                    if et.slots() != 1 {
                        return Ok(None);
                    }
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(et),
                            InstOp::ArrayLoad {
                                arr: sv[0],
                                slice_meta: Some(sv[1]),
                                idx,
                                offset: 0,
                                extra_dsts: Vec::new(),
                            },
                        )
                        .1);
                }
                let Type::DynArray(elem) = self.expr_type(object) else {
                    return Ok(None);
                };
                if !self.expr_type(index).is_int() {
                    return Err("array indices and slice endpoints must be integers".into());
                }
                let Some(et) = lower_type(self.checked, &elem) else {
                    return Ok(None);
                };
                if et.slots() != 1 {
                    return Ok(None);
                }
                let Some(arr) = self.lower_expr(object)? else {
                    return Ok(None);
                };
                let Some(idx) = self.lower_expr(index)? else {
                    return Ok(None);
                };
                Ok(self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(et),
                        InstOp::ArrGet1 {
                            arr,
                            idx,
                        },
                    )
                    .1)
            }
            AstNode::StructLit {
                fields,
                ..
            } => {
                let ty = self.expr_type(expr_id);
                let (id, is_arena) = match ty {
                    Type::RefStruct(id) => (id, false),
                    Type::ArenaStruct(id) => (id, true),
                    _ => return Ok(None),
                };
                self.lower_allocated_struct(id, is_arena, fields)
            }
            AstNode::MapLit {
                entries,
            } => {
                let Type::Map(key_ty, val_ty) = self.expr_type(expr_id) else {
                    return Ok(None);
                };
                if key_ty.is_int()
                    && (val_ty.is_int() || val_ty.is_float() || *val_ty == Type::Bool)
                {
                    let map = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::ArcHandle),
                            InstOp::MapNew {
                                val_slots: 1,
                                key_kind: 0,
                            },
                        )
                        .1
                        .unwrap();
                    for &eid in self.module.arena.slice(entries) {
                        let AstNode::MapEntry {
                            key,
                            value,
                        } = *self.module.arena.get(eid)
                        else {
                            return Ok(None);
                        };
                        let Some(k) = self.lower_expr(key)? else {
                            return Ok(None);
                        };
                        let Some(v) = self.lower_expr(value)? else {
                            return Ok(None);
                        };
                        self.func.push_inst(
                            self.cur_bb,
                            None,
                            InstOp::MapInsert {
                                map,
                                key: k,
                                val: v,
                            },
                        );
                    }
                    return Ok(Some(map));
                }
                let map = self.emit_new_map(&key_ty, &val_ty)?;
                for &eid in self.module.arena.slice(entries) {
                    let AstNode::MapEntry {
                        key,
                        value,
                    } = *self.module.arena.get(eid)
                    else {
                        return Ok(None);
                    };
                    let Some(kvals) = self.lower_any_vals(key, &key_ty)? else {
                        return Ok(None);
                    };
                    let Some(vvals) = self.lower_any_vals(value, &val_ty)? else {
                        return Ok(None);
                    };
                    self.emit_general_map_insert(map, &key_ty, kvals, &val_ty, vvals);
                }
                Ok(Some(map))
            }
            AstNode::ArrayLit {
                elems,
            } => {
                let Type::DynArray(elem) = self.expr_type(expr_id) else {
                    return Ok(None);
                };
                let Some(et) = lower_type(self.checked, &elem) else {
                    return Ok(None);
                };
                let (arc_mask, str_mask) = self.type_drop_masks(&elem)?;
                let arr = self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(IrType::ArcHandle),
                        InstOp::ArrayNew {
                            elem_slots: et.slots().max(1),
                            arc_mask,
                            str_mask,
                        },
                    )
                    .1
                    .unwrap();
                for &eid in self.module.arena.slice(elems) {
                    let actual = self.expr_type(eid);
                    if actual != *elem
                        && !(actual.is_int() && elem.is_int())
                        && !(actual.is_float() && elem.is_float())
                    {
                        return Err(format!(
                            "expected `{elem}`, found `{actual}` in bytecode expression"
                        ));
                    }
                    let Some(vals) = self.lower_any_vals(eid, &elem)? else {
                        return Ok(None);
                    };
                    self.emit_str_retains(&elem, &vals);
                    self.func.push_inst(
                        self.cur_bb,
                        None,
                        InstOp::ArrayPush {
                            arr,
                            vals,
                        },
                    );
                }
                Ok(Some(arr))
            }
            AstNode::Call {
                callee,
                args,
                trailing_block: None,
            } => {
                if let AstNode::FieldAccess {
                    object,
                    field,
                } = *self.module.arena.get(callee)
                    && self.module.interner.resolve(field) == "push"
                    && let Type::DynArray(elem) = self.expr_type(object)
                    && let [arg] = self.module.arena.slice(args)
                    && let AstNode::CallArg {
                        value,
                        ..
                    } = *self.module.arena.get(*arg)
                {
                    let Some(arr) = self.lower_expr(object)? else {
                        return Ok(None);
                    };
                    let Some(vals) = self.lower_any_vals(value, &elem)? else {
                        return Ok(None);
                    };
                    self.emit_str_retains(&elem, &vals);
                    self.func.push_inst(
                        self.cur_bb,
                        None,
                        InstOp::ArrayPush {
                            arr,
                            vals,
                        },
                    );
                    return Ok(Some(self.emit_const_i64(0)));
                }
                // `arena_alloc(StructLit)` or `arena_alloc(existing_arena_struct)`
                if let AstNode::Ident(sym) = *self.module.arena.get(callee)
                    && self.module.interner.resolve(sym) == "arena_alloc"
                    && let [arg] = self.module.arena.slice(args)
                    && let AstNode::CallArg {
                        value,
                        ..
                    } = *self.module.arena.get(*arg)
                    && let Type::ArenaStruct(id) = self.expr_type(value)
                {
                    if let AstNode::StructLit {
                        fields,
                        ..
                    } = *self.module.arena.get(value)
                    {
                        return self.lower_allocated_struct(id, true, fields);
                    }
                    let Some(src_ptr) = self.lower_expr(value)? else {
                        return Ok(None);
                    };
                    let Some(s) = self.checked.get_struct(id) else {
                        return Ok(None);
                    };
                    let total_slots: u8 = s
                        .fields
                        .iter()
                        .fold(0u8, |acc, f| acc.saturating_add(self.type_slots(&f.ty).max(1)))
                        .max(1);
                    let dst_ptr = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::ArenaPtr),
                            InstOp::ArenaAlloc {
                                size_bytes: u16::from(total_slots) * 8,
                                align_shift: 3,
                            },
                        )
                        .1
                        .unwrap();
                    for off in 0..total_slots {
                        let v = self
                            .func
                            .push_inst(
                                self.cur_bb,
                                Some(IrType::I64),
                                InstOp::LoadArenaField {
                                    ptr: src_ptr,
                                    slot_off: off,
                                },
                            )
                            .1
                            .unwrap();
                        self.func.push_inst(
                            self.cur_bb,
                            None,
                            InstOp::StoreArenaField {
                                ptr: dst_ptr,
                                slot_off: off,
                                val: v,
                            },
                        );
                    }
                    return Ok(Some(dst_ptr));
                }
                // `len(a)` or `a.len()`
                if let AstNode::Ident(sym) = *self.module.arena.get(callee)
                    && self.module.interner.resolve(sym) == "len"
                    && let [arg] = self.module.arena.slice(args)
                    && let AstNode::CallArg {
                        value,
                        ..
                    } = *self.module.arena.get(*arg)
                    && matches!(self.expr_type(value), Type::DynArray(_) | Type::Map(_, _))
                {
                    let Some(arr) = self.lower_expr(value)? else {
                        return Ok(None);
                    };
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::ArrayLen {
                                arr,
                                slice_meta: None,
                            },
                        )
                        .1);
                }
                if let AstNode::FieldAccess {
                    object,
                    field,
                } = *self.module.arena.get(callee)
                    && self.module.interner.resolve(field) == "len"
                    && args.is_empty()
                    && self.expr_type(object) == Type::Str
                {
                    let Some(vs) = self.lower_struct_expr(object)? else {
                        return Ok(None);
                    };
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::StrLen {
                                src: [vs[0], vs[1]],
                            },
                        )
                        .1);
                }
                if let AstNode::FieldAccess {
                    object,
                    field,
                } = *self.module.arena.get(callee)
                    && self.module.interner.resolve(field) == "len"
                    && args.is_empty()
                    && matches!(self.expr_type(object), Type::DynArray(_) | Type::Map(_, _))
                {
                    let Some(arr) = self.lower_expr(object)? else {
                        return Ok(None);
                    };
                    return Ok(self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::ArrayLen {
                                arr,
                                slice_meta: None,
                            },
                        )
                        .1);
                }
                if let Some(&target_fn) = self.checked.call_targets.get(&(self.mod_id, expr_id)) {
                    let finfo = self.checked.functions[target_fn.0].clone();
                    let target_mod = self.graph.get(finfo.module);
                    if target_mod.is_builtin
                        && target_mod.name == "std.io"
                        && matches!(finfo.name.as_str(), "print" | "println")
                    {
                        let arg_slice: Vec<AstId> = self.module.arena.slice(args).to_vec();
                        let (host_name, arg_vals) =
                            if finfo.name == "println" && arg_slice.is_empty() {
                                ("std.io.__println_empty".to_owned(), Vec::new())
                            } else if let [arg] = arg_slice.as_slice()
                                && let AstNode::CallArg {
                                    value,
                                    ..
                                } = *self.module.arena.get(*arg)
                            {
                                let arg_ty = self.expr_type(value);
                                let suffix = match arg_ty {
                                    Type::I64 | Type::I32 => "i64",
                                    Type::U64 | Type::U8 => "u64",
                                    Type::F64 | Type::F32 => "f64",
                                    Type::Bool => "bool",
                                    Type::Str => "str",
                                    _ => {
                                        return Err(format!(
                                            "unsupported argument type `{arg_ty}` for `std.io.{}`",
                                            finfo.name
                                        ));
                                    }
                                };
                                let Some(vals) = self.lower_any_vals(value, &arg_ty)? else {
                                    return Ok(None);
                                };
                                (format!("std.io.__{}_{suffix}", finfo.name), vals)
                            } else {
                                return Err(format!(
                                    "wrong argument count for `std.io.{}`",
                                    finfo.name
                                ));
                            };
                        self.func.push_inst(
                            self.cur_bb,
                            None,
                            InstOp::CallHost {
                                name: host_name,
                                args: arg_vals,
                                extra_ret: None,
                            },
                        );
                        return Ok(Some(self.emit_const_i64(0)));
                    }
                    if target_mod.is_builtin
                        && target_mod.name == "std.math"
                        && matches!(finfo.name.as_str(), "abs" | "min" | "max" | "clamp")
                    {
                        let call_ty = self.expr_type(expr_id);
                        let host_name = match (finfo.name.as_str(), &call_ty) {
                            ("abs", Type::I64) => "std.math.__abs_i64".to_string(),
                            ("min", Type::I64) => "std.math.__min_i64".to_string(),
                            ("max", Type::I64) => "std.math.__max_i64".to_string(),
                            ("clamp", Type::I64) => "std.math.__clamp_i64".to_string(),
                            ("clamp", Type::F64) => "std.math.__clamp_f64".to_string(),
                            (n, Type::F64) => format!("std.math.{n}"),
                            _ => {
                                return Err(format!(
                                    "unsupported type `{call_ty}` for `std.math.{}`",
                                    finfo.name
                                ));
                            }
                        };
                        let mut arg_vals = Vec::new();
                        for &aid in self.module.arena.slice(args) {
                            if let AstNode::CallArg {
                                value,
                                ..
                            } = *self.module.arena.get(aid)
                            {
                                let Some(v) = self.lower_expr(value)? else {
                                    return Ok(None);
                                };
                                arg_vals.push(v);
                            }
                        }
                        let ret_ir = if call_ty == Type::I64 {
                            IrType::I64
                        } else {
                            IrType::F64
                        };
                        let (_, val) = self.func.push_inst(
                            self.cur_bb,
                            Some(ret_ir),
                            InstOp::CallHost {
                                name: host_name,
                                args: arg_vals,
                                extra_ret: None,
                            },
                        );
                        return Ok(val);
                    }
                    if let Some(host_name) = host_import_name(self.graph, self.checked, target_fn) {
                        let Some(ret_ty) = lower_type(self.checked, &finfo.ret) else {
                            return Ok(None);
                        };
                        let Some(arg_vals) = self.lower_call_args(&finfo, callee, args)? else {
                            return Ok(None);
                        };
                        let res_ty = if matches!(finfo.ret, Type::Unit) {
                            None
                        } else {
                            Some(ret_ty)
                        };
                        let (_, val) = self.func.push_inst(
                            self.cur_bb,
                            res_ty,
                            InstOp::CallHost {
                                name: host_name,
                                args: arg_vals,
                                extra_ret: None,
                            },
                        );
                        return Ok(Some(val.unwrap_or_else(|| self.emit_const_i64(0))));
                    }
                }
                if let Some(v) = self.try_inline_leaf_call_scalar(expr_id, callee, args)? {
                    return Ok(Some(v));
                }
                let Some(&target_fn) = self.checked.call_targets.get(&(self.mod_id, expr_id))
                else {
                    let target = match self.module.arena.get(callee) {
                        AstNode::Ident(name)
                        | AstNode::FieldAccess {
                            field: name,
                            ..
                        } => self.module.interner.resolve(*name),
                        _ => "<expression>",
                    };
                    return Err(format!("unsupported call to `{target}`"));
                };
                let finfo = self.checked.functions[target_fn.0].clone();
                let Some(ret_ty) = lower_type(self.checked, &finfo.ret) else {
                    return Ok(None);
                };
                if ret_ty.slots() > 1 {
                    return Ok(None);
                }
                let Some(arg_vals) = self.lower_call_args(&finfo, callee, args)? else {
                    return Ok(None);
                };
                Ok(self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(ret_ty),
                        InstOp::Call {
                            callee: finfo.id,
                            args: arg_vals,
                            extra_rets: Vec::new(),
                        },
                    )
                    .1)
            }
            AstNode::TrailingBlock {
                expr,
                block,
            } => {
                let Some(val) = self.lower_expr(expr)? else {
                    return Ok(None);
                };
                self.func.push_inst(self.cur_bb, None, InstOp::CtxPush(val));
                if !self.lower_stmt(block)? {
                    return Ok(None);
                }
                self.func.push_inst(self.cur_bb, Some(IrType::I64), InstOp::CtxPop);
                Ok(Some(val))
            }
            ref node => Err(format!("unsupported expression {node:?}")),
        }
    }

    #[allow(clippy::type_complexity)]
    fn lower_counted_for(
        &mut self,
        iv_name: String,
        start_val: ValId,
        end_val: ValId,
        cmp_op: CmpOp,
        body: AstId,
        elem_load: Option<(String, Type, ValId, Option<ValId>, Option<(Type, String)>)>,
    ) -> Result<bool, String> {
        let mut mutated = HashSet::new();
        self.collect_assigned_vars(body, &mut mutated);
        let mut loop_vars: Vec<String> =
            mutated.into_iter().filter(|k| self.env.contains_key(k) && k != &iv_name).collect();
        loop_vars.sort();

        let preheader_bb = self.func.new_block();
        let header_bb = self.func.new_block();
        let body_bb = self.func.new_block();
        let step_bb = self.func.new_block();
        let exit_bb = self.func.new_block();

        self.func.set_term(
            self.cur_bb,
            Terminator::Jump {
                target: preheader_bb,
                args: Vec::new(),
            },
        );

        let mut init_args = vec![start_val];
        for k in &loop_vars {
            match &self.env[k] {
                EnvVal::Scalar(v) => init_args.push(*v),
                EnvVal::Struct(vs) => init_args.extend_from_slice(vs),
            }
        }
        self.func.set_term(
            preheader_bb,
            Terminator::Jump {
                target: header_bb,
                args: init_args,
            },
        );

        let iv_param = self.func.add_block_param(header_bb, IrType::I64);
        let mut header_env = self.env.clone();
        header_env.insert(iv_name.clone(), EnvVal::Scalar(iv_param));
        let mut exit_env_vals = Vec::with_capacity(loop_vars.len());
        for k in &loop_vars {
            match &self.env[k] {
                EnvVal::Scalar(v) => {
                    let ty = self.func.val_types[v.0 as usize];
                    let hp = self.func.add_block_param(header_bb, ty);
                    header_env.insert(k.clone(), EnvVal::Scalar(hp));
                    let ep = self.func.add_block_param(exit_bb, ty);
                    exit_env_vals.push(EnvVal::Scalar(ep));
                }
                EnvVal::Struct(vs) => {
                    let mut hps = Vec::with_capacity(vs.len());
                    let mut eps = Vec::with_capacity(vs.len());
                    for &v in vs {
                        let ty = self.func.val_types[v.0 as usize];
                        hps.push(self.func.add_block_param(header_bb, ty));
                        eps.push(self.func.add_block_param(exit_bb, ty));
                    }
                    header_env.insert(k.clone(), EnvVal::Struct(hps));
                    exit_env_vals.push(EnvVal::Struct(eps));
                }
            }
        }

        let flatten_vars = |env: &HashMap<String, EnvVal>, vars: &[String]| -> Vec<ValId> {
            let mut out = Vec::new();
            for k in vars {
                match &env[k] {
                    EnvVal::Scalar(v) => out.push(*v),
                    EnvVal::Struct(vs) => out.extend_from_slice(vs),
                }
            }
            out
        };

        self.cur_bb = header_bb;
        self.env = header_env;
        self.terminated = false;
        let cond_val = self
            .func
            .push_inst(
                header_bb,
                Some(IrType::Bool),
                InstOp::Cmp {
                    op: cmp_op,
                    lhs: iv_param,
                    rhs: end_val,
                },
            )
            .1
            .unwrap();
        let exit_args = flatten_vars(&self.env, &loop_vars);
        self.func.set_term(
            header_bb,
            Terminator::Branch {
                cond: cond_val,
                then_bb: body_bb,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: exit_args,
            },
        );

        self.cur_bb = body_bb;
        self.terminated = false;
        let mut elem_binding_name = None;
        let mut map_key_binding = None;
        if let Some((bname, elem_ty, arr, slice_meta, map_key)) = elem_load {
            let key_w = map_key.as_ref().map_or(0, |(kt, _)| self.type_slots(kt));
            if let Some((kt, kname)) = map_key {
                let kw = self.type_slots(&kt).max(1);
                let mut extra_dsts = Vec::with_capacity(kw.saturating_sub(1) as usize);
                for _ in 1..kw {
                    extra_dsts.push(self.func.new_val(IrType::I64, DEF_PARAM));
                }
                let (iid, Some(first)) = self.func.push_inst(
                    body_bb,
                    Some(IrType::I64),
                    InstOp::ArrayLoad {
                        arr,
                        slice_meta: None,
                        idx: iv_param,
                        offset: 0,
                        extra_dsts: extra_dsts.clone(),
                    },
                ) else {
                    return Ok(false);
                };
                for &d in &extra_dsts {
                    self.func.val_defs[d.0 as usize] = iid;
                }
                if kw == 1 {
                    self.env.insert(kname.clone(), EnvVal::Scalar(first));
                } else {
                    let mut vs = vec![first];
                    vs.extend(extra_dsts);
                    self.env.insert(kname.clone(), EnvVal::Struct(vs));
                }
                map_key_binding = Some(kname);
            }
            let slots = self.type_slots(&elem_ty).max(1);
            if slots == 1 && slice_meta.is_none() && key_w == 0 {
                let et = lower_type(self.checked, &elem_ty).unwrap_or(IrType::I64);
                let v = self
                    .func
                    .push_inst(
                        body_bb,
                        Some(et),
                        InstOp::ArrGet1 {
                            arr,
                            idx: iv_param,
                        },
                    )
                    .1
                    .unwrap();
                self.env.insert(bname.clone(), EnvVal::Scalar(v));
            } else {
                let mut extra_dsts = Vec::with_capacity(slots.saturating_sub(1) as usize);
                for _ in 1..slots {
                    extra_dsts.push(self.func.new_val(IrType::I64, DEF_PARAM));
                }
                let (iid, Some(first)) = self.func.push_inst(
                    body_bb,
                    Some(IrType::I64),
                    InstOp::ArrayLoad {
                        arr,
                        slice_meta,
                        idx: iv_param,
                        offset: key_w,
                        extra_dsts: extra_dsts.clone(),
                    },
                ) else {
                    return Ok(false);
                };
                for &d in &extra_dsts {
                    self.func.val_defs[d.0 as usize] = iid;
                }
                if slots == 1 {
                    self.env.insert(bname.clone(), EnvVal::Scalar(first));
                } else {
                    let mut vs = vec![first];
                    vs.extend(extra_dsts);
                    self.env.insert(bname.clone(), EnvVal::Struct(vs));
                }
            }
            elem_binding_name = Some(bname);
        }

        let mut step_params = Vec::with_capacity(loop_vars.len());
        for k in &loop_vars {
            match &self.env[k] {
                EnvVal::Scalar(v) => {
                    let ty = self.func.val_types[v.0 as usize];
                    step_params.push(self.func.add_block_param(step_bb, ty));
                }
                EnvVal::Struct(vs) => {
                    for &v in vs {
                        let ty = self.func.val_types[v.0 as usize];
                        step_params.push(self.func.add_block_param(step_bb, ty));
                    }
                }
            }
        }

        self.loops.push(LoopInfo {
            header_bb: step_bb,
            exit_bb,
            loop_vars: loop_vars.clone(),
        });
        if !self.lower_stmt(body)? {
            self.loops.pop();
            return Ok(false);
        }
        self.loops.pop();

        if !self.terminated {
            let step_args = flatten_vars(&self.env, &loop_vars);
            self.func.set_term(
                self.cur_bb,
                Terminator::Jump {
                    target: step_bb,
                    args: step_args,
                },
            );
        }
        let next_iv = self
            .func
            .push_inst(
                step_bb,
                Some(IrType::I64),
                InstOp::AddI64Imm {
                    lhs: iv_param,
                    imm: 1,
                },
            )
            .1
            .unwrap();
        let mut back_args = vec![next_iv];
        back_args.extend(step_params);
        self.func.set_term(
            step_bb,
            Terminator::Jump {
                target: header_bb,
                args: back_args,
            },
        );

        self.cur_bb = exit_bb;
        self.terminated = false;
        self.env.remove(&iv_name);
        if let Some(bn) = elem_binding_name {
            self.env.remove(&bn);
        }
        if let Some(kn) = map_key_binding {
            self.env.remove(&kn);
        }
        for (k, ev) in loop_vars.into_iter().zip(exit_env_vals) {
            self.env.insert(k, ev);
        }
        Ok(true)
    }

    fn lower_any_vals(&mut self, expr_id: AstId, ty: &Type) -> Result<Option<Vec<ValId>>, String> {
        if self.type_slots(ty) > 1 || matches!(ty, Type::Struct(_)) {
            self.lower_struct_expr(expr_id)
        } else {
            Ok(self.lower_expr(expr_id)?.map(|v| vec![v]))
        }
    }

    fn emit_general_map_insert(
        &mut self,
        map: ValId,
        key_ty: &Type,
        key_vals: Vec<ValId>,
        val_ty: &Type,
        val_vals: Vec<ValId>,
    ) {
        let is_str = *key_ty == Type::Str;
        let key_w = key_vals.len() as u8;
        let idx = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::I64),
                InstOp::MapFind {
                    map,
                    key_vals: key_vals.clone(),
                    is_str,
                },
            )
            .1
            .unwrap();
        let neg1 = self.emit_const_i64(-1);
        let missing = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::Bool),
                InstOp::Cmp {
                    op: CmpOp::Eq,
                    lhs: idx,
                    rhs: neg1,
                },
            )
            .1
            .unwrap();
        let push_bb = self.func.new_block();
        let store_bb = self.func.new_block();
        let done_bb = self.func.new_block();
        self.func.set_term(
            self.cur_bb,
            Terminator::Branch {
                cond: missing,
                then_bb: push_bb,
                then_args: Vec::new(),
                else_bb: store_bb,
                else_args: Vec::new(),
            },
        );
        self.cur_bb = push_bb;
        self.emit_str_retains(key_ty, &key_vals);
        self.emit_str_retains(val_ty, &val_vals);
        let mut entry = key_vals;
        entry.extend_from_slice(&val_vals);
        self.func.push_inst(
            push_bb,
            None,
            InstOp::ArrayPush {
                arr: map,
                vals: entry,
            },
        );
        self.func.set_term(
            push_bb,
            Terminator::Jump {
                target: done_bb,
                args: Vec::new(),
            },
        );
        self.cur_bb = store_bb;
        self.emit_str_retains(val_ty, &val_vals);
        self.func.push_inst(
            store_bb,
            None,
            InstOp::ArrayStore {
                arr: map,
                slice_meta: None,
                idx,
                offset: key_w,
                vals: val_vals,
            },
        );
        self.func.set_term(
            store_bb,
            Terminator::Jump {
                target: done_bb,
                args: Vec::new(),
            },
        );
        self.cur_bb = done_bb;
    }

    fn lower_allocated_struct(
        &mut self,
        id: crate::types::TypeDefId,
        is_arena: bool,
        fields: lunaria_syntax::AstRange,
    ) -> Result<Option<ValId>, String> {
        let Some(s) = self.checked.get_struct(id) else {
            return Ok(None);
        };
        let mut slot_offsets = Vec::with_capacity(s.fields.len());
        let mut total_slots = 0u8;
        for f in &s.fields {
            let w = lower_type(self.checked, &f.ty).map(|t| t.slots().max(1)).unwrap_or(1);
            slot_offsets.push((f.name.clone(), total_slots, f.ty.clone(), w));
            total_slots = total_slots.saturating_add(w);
        }
        let size_bytes = u16::from(total_slots.max(1)) * 8;
        let obj = if is_arena {
            self.func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::ArenaPtr),
                    InstOp::ArenaAlloc {
                        size_bytes,
                        align_shift: 3,
                    },
                )
                .1
                .unwrap()
        } else {
            let (arc_mask, str_mask) = self.struct_drop_masks(id)?;
            self.func
                .push_inst(
                    self.cur_bb,
                    Some(IrType::ArcHandle),
                    InstOp::ArcAlloc {
                        size_bytes,
                        arc_mask,
                        str_mask,
                    },
                )
                .1
                .unwrap()
        };
        let mut inited = vec![false; total_slots as usize];
        for &fid in self.module.arena.slice(fields) {
            let AstNode::StructLitField {
                name,
                value,
            } = *self.module.arena.get(fid)
            else {
                return Ok(None);
            };
            let fname = self.module.interner.resolve(name);
            let Some((_, off, fty, _)) = slot_offsets.iter().find(|(n, _, _, _)| n == fname) else {
                return Ok(None);
            };
            let Some(vals) = self.lower_any_vals(value, fty)? else {
                return Ok(None);
            };
            if !is_arena {
                self.emit_str_retains(fty, &vals);
            }
            for (i, v) in vals.into_iter().enumerate() {
                let slot_off = *off + i as u8;
                inited[slot_off as usize] = true;
                self.emit_mem_store(obj, slot_off, is_arena, v);
            }
        }
        for (_, off, fty, w) in &slot_offsets {
            if !inited[*off as usize] {
                if !is_arena && self.has_eager_default(fty) {
                    let vals = self.emit_default_vals(fty)?;
                    for (i, v) in vals.into_iter().enumerate() {
                        self.emit_mem_store(obj, *off + i as u8, false, v);
                    }
                } else if is_arena {
                    let z = self.emit_const_i64(0);
                    for i in 0..*w {
                        self.emit_mem_store(obj, *off + i, true, z);
                    }
                }
            }
        }
        Ok(Some(obj))
    }

    fn lower_call_args(
        &mut self,
        finfo: &crate::checker::FnInfo,
        callee: AstId,
        args: lunaria_syntax::AstRange,
    ) -> Result<Option<Vec<ValId>>, String> {
        let mut arg_vals = Vec::new();
        if let Some(ref rty) = finfo.receiver_type
            && let AstNode::FieldAccess {
                object,
                ..
            } = *self.module.arena.get(callee)
        {
            if matches!(rty, Type::Struct(_)) {
                let Some(vs) = self.lower_struct_expr(object)? else {
                    return Ok(None);
                };
                arg_vals.extend(vs);
            } else {
                let Some(v) = self.lower_expr(object)? else {
                    return Ok(None);
                };
                arg_vals.push(v);
            }
        }
        let mut ordered = vec![None; finfo.params.len()];
        for (i, &aid) in self.module.arena.slice(args).iter().enumerate() {
            let AstNode::CallArg {
                name,
                value,
            } = *self.module.arena.get(aid)
            else {
                return Ok(None);
            };
            let pos = name
                .and_then(|nsym| {
                    let nstr = self.module.interner.resolve(nsym);
                    finfo.params.iter().position(|p| p.name == nstr)
                })
                .or(Some(i));
            if let Some(idx) = pos.filter(|&idx| idx < ordered.len()) {
                ordered[idx] = Some(value);
            }
        }
        for (param, arg_opt) in finfo.params.iter().zip(ordered) {
            let Some(aval) = arg_opt else {
                return Ok(None);
            };
            if self.type_slots(&param.ty) > 1 {
                let Some(vs) = self.lower_struct_expr(aval)? else {
                    return Ok(None);
                };
                arg_vals.extend(vs);
            } else {
                let Some(v) = self.lower_expr(aval)? else {
                    return Ok(None);
                };
                arg_vals.push(v);
            }
        }
        Ok(Some(arg_vals))
    }

    fn try_inline_leaf_call_scalar(
        &mut self,
        call_id: AstId,
        callee: AstId,
        args: lunaria_syntax::AstRange,
    ) -> Result<Option<ValId>, String> {
        Ok(self.try_inline_leaf_call_env(call_id, callee, args)?.and_then(|ev| ev.as_scalar()))
    }

    fn try_inline_leaf_call_struct(
        &mut self,
        call_id: AstId,
        callee: AstId,
        args: lunaria_syntax::AstRange,
    ) -> Result<Option<Vec<ValId>>, String> {
        Ok(match self.try_inline_leaf_call_env(call_id, callee, args)? {
            Some(EnvVal::Struct(vs)) => Some(vs),
            _ => None,
        })
    }

    fn try_inline_leaf_call_env(
        &mut self,
        call_id: AstId,
        callee: AstId,
        args: lunaria_syntax::AstRange,
    ) -> Result<Option<EnvVal>, String> {
        let Some(&target_fn) = self.checked.call_targets.get(&(self.mod_id, call_id)) else {
            return Ok(None);
        };
        let f = self.checked.functions[target_fn.0].clone();
        if f.module != self.mod_id {
            return Ok(None);
        }
        let AstNode::FnDecl {
            receiver,
            body,
            ..
        } = *self.module.arena.get(f.ast_id)
        else {
            return Ok(None);
        };
        let AstNode::Block {
            stmts,
        } = *self.module.arena.get(body)
        else {
            return Ok(None);
        };
        let stmt_slice = self.module.arena.slice(stmts);
        if stmt_slice.is_empty() || stmt_slice.len() > 4 {
            return Ok(None);
        }
        let AstNode::Return {
            value: Some(ret_expr),
        } = *self.module.arena.get(*stmt_slice.last().unwrap())
        else {
            return Ok(None);
        };
        for &sid in &stmt_slice[..stmt_slice.len() - 1] {
            if !matches!(
                *self.module.arena.get(sid),
                AstNode::VarDecl {
                    init: Some(_),
                    ..
                }
            ) {
                return Ok(None);
            }
        }

        let mut call_env: HashMap<String, EnvVal> = HashMap::new();
        if let Some(rid) = receiver
            && let AstNode::Param {
                name,
                ..
            } = *self.module.arena.get(rid)
            && let Some(ref rty) = f.receiver_type
            && let AstNode::FieldAccess {
                object,
                ..
            } = *self.module.arena.get(callee)
        {
            let ev = if matches!(rty, Type::Struct(_)) {
                let Some(vs) = self.lower_struct_expr(object)? else {
                    return Ok(None);
                };
                EnvVal::Struct(vs)
            } else {
                let Some(v) = self.lower_expr(object)? else {
                    return Ok(None);
                };
                EnvVal::Scalar(v)
            };
            call_env.insert(self.module.interner.resolve(name).to_string(), ev);
        }

        let arg_slice = self.module.arena.slice(args);
        if arg_slice.len() != f.params.len() {
            return Ok(None);
        }
        for (param, &aid) in f.params.iter().zip(arg_slice.iter()) {
            let AstNode::CallArg {
                value,
                ..
            } = *self.module.arena.get(aid)
            else {
                return Ok(None);
            };
            let ev = if matches!(param.ty, Type::Struct(_)) {
                let Some(vs) = self.lower_struct_expr(value)? else {
                    return Ok(None);
                };
                EnvVal::Struct(vs)
            } else {
                let Some(v) = self.lower_expr(value)? else {
                    return Ok(None);
                };
                EnvVal::Scalar(v)
            };
            call_env.insert(param.name.clone(), ev);
        }

        let saved_env = std::mem::replace(&mut self.env, call_env);
        for &sid in &stmt_slice[..stmt_slice.len() - 1] {
            if !self.lower_stmt(sid)? {
                self.env = saved_env;
                return Ok(None);
            }
        }
        let res = if matches!(f.ret, Type::Struct(_)) {
            self.lower_struct_expr(ret_expr)?.map(EnvVal::Struct)
        } else {
            self.lower_expr(ret_expr)?.map(EnvVal::Scalar)
        };
        self.env = saved_env;
        Ok(res)
    }
}

fn host_import_name(graph: &ModuleGraph, checked: &CheckedProgram, fid: FnId) -> Option<String> {
    let f = &checked.functions[fid.0];
    let m = graph.get(f.module);
    if f.caps.iter().any(|c| {
        matches!(c, lunaria_syntax::CapabilityKind::Custom(sym) if m.interner.resolve(*sym) == "host")
    }) {
        return Some(f.name.clone());
    }
    if m.is_builtin
        && matches!(
            (m.name.as_str(), f.name.as_str()),
            (
                "std.math",
                "sqrt" | "sin" | "cos" | "tan" | "abs" | "floor" | "ceil" | "pow" | "min" | "max",
            ) | ("std.fs", "read_text" | "write_text" | "exists")
        )
    {
        return Some(format!("{}.{}", m.name, f.name));
    }
    None
}

fn assign_to_bin(op: AssignOp) -> BinOp {
    match op {
        AssignOp::AddAssign => BinOp::Add,
        AssignOp::SubAssign => BinOp::Sub,
        AssignOp::MulAssign => BinOp::Mul,
        AssignOp::DivAssign => BinOp::Div,
        AssignOp::RemAssign => BinOp::Rem,
        AssignOp::Assign => unreachable!(),
    }
}

fn to_cmp_op(
    op: BinOp,
    is_float: bool,
    is_unsigned: bool,
    l: ValId,
    r: ValId,
) -> Option<(CmpOp, ValId, ValId)> {
    match op {
        BinOp::Eq => Some((
            if is_float {
                CmpOp::EqF64
            } else {
                CmpOp::Eq
            },
            l,
            r,
        )),
        BinOp::Ne => Some((
            if is_float {
                CmpOp::NeF64
            } else {
                CmpOp::Ne
            },
            l,
            r,
        )),
        BinOp::Lt => Some((
            if is_float {
                CmpOp::LtF64
            } else if is_unsigned {
                CmpOp::LtU64
            } else {
                CmpOp::LtI64
            },
            l,
            r,
        )),
        BinOp::Le => Some((
            if is_float {
                CmpOp::LeF64
            } else if is_unsigned {
                CmpOp::LeU64
            } else {
                CmpOp::LeI64
            },
            l,
            r,
        )),
        BinOp::Gt => {
            if is_float {
                Some((CmpOp::LtF64, r, l))
            } else if is_unsigned {
                Some((CmpOp::LtU64, r, l))
            } else {
                Some((CmpOp::GtI64, l, r))
            }
        }
        BinOp::Ge => {
            if is_float {
                Some((CmpOp::LeF64, r, l))
            } else if is_unsigned {
                Some((CmpOp::LeU64, r, l))
            } else {
                Some((CmpOp::GeI64, l, r))
            }
        }
        _ => None,
    }
}
