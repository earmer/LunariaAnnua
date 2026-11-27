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

use lunaria_syntax::{AssignOp, AstId, AstNode, BinOp, UnaryOp};

use super::{BlockId, CmpOp, DEF_PARAM, InstOp, IrFunc, IrType, Terminator, ValId};
use crate::checker::{CheckedProgram, FnId};
use crate::resolver::{LoadedModule, ModuleGraph};
use crate::types::{ModuleId, Type};

/// Lowers `fn_id` to `IrFunc`, or returns `Ok(None)` if it uses a construct
/// handled by the fallback codegen.
pub fn lower_function(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
    fn_id: FnId,
) -> Result<Option<IrFunc>, String> {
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
        && let AstNode::Param { name, .. } = *module.arena.get(rid)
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
        checked,
        module,
        mod_id: f.module,
        func,
        cur_bb: entry,
        env,
        terminated: false,
        loops: Vec::new(),
    };

    if !lowerer.lower_stmt(body)? {
        return Ok(None);
    }

    if !lowerer.terminated {
        let zero = lowerer.emit_const_i64(0);
        lowerer.func.set_term(lowerer.cur_bb, Terminator::Return { vals: vec![zero] });
    }

    Ok(Some(lowerer.func))
}

fn lower_type(checked: &CheckedProgram, ty: &Type) -> Option<IrType> {
    match ty {
        Type::Unit => Some(IrType::Unit),
        Type::Bool => Some(IrType::Bool),
        Type::I32 | Type::I64 => Some(IrType::I64),
        Type::U8 | Type::U64 => Some(IrType::U64),
        Type::F32 | Type::F64 => Some(IrType::F64),
        Type::DynArray(_) | Type::RefStruct(_) => Some(IrType::ArcHandle),
        Type::ArenaStruct(_) => Some(IrType::ArenaPtr),
        Type::Struct(id) => {
            let s = checked.get_struct(*id)?;
            let slots = s.fields.len() as u8;
            if slots == 0 {
                return None;
            }
            Some(IrType::Struct { def: *id, slots })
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
    checked: &'a CheckedProgram,
    module: &'a LoadedModule,
    mod_id: ModuleId,
    func: IrFunc,
    cur_bb: BlockId,
    env: HashMap<String, EnvVal>,
    terminated: bool,
    loops: Vec<LoopInfo>,
}

impl<'a> Lowerer<'a> {
    fn expr_type(&self, id: AstId) -> Type {
        self.checked
            .expr_type(self.mod_id, id)
            .cloned()
            .unwrap_or(Type::I64)
    }

    fn emit_const_i64(&mut self, v: i64) -> ValId {
        self.func
            .push_inst(self.cur_bb, Some(IrType::I64), InstOp::ConstI64(v))
            .1
            .unwrap()
    }

    fn is_pure_bool_expr(&self, id: AstId) -> bool {
        match *self.module.arena.get(id) {
            AstNode::IntLit(_) | AstNode::BoolLit(_) | AstNode::Ident(_) => true,
            AstNode::Unary { operand, .. } | AstNode::FieldAccess { object: operand, .. } => {
                self.is_pure_bool_expr(operand)
            }
            AstNode::Binary { op, lhs, rhs } => {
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
            AstNode::Block { stmts } => {
                for &s in self.module.arena.slice(stmts) {
                    self.collect_assigned_vars(s, out);
                }
            }
            AstNode::Assign { target, .. } => {
                match *self.module.arena.get(target) {
                    AstNode::Ident(sym) => {
                        out.insert(self.module.interner.resolve(sym).to_string());
                    }
                    AstNode::FieldAccess { object, .. } => {
                        if let AstNode::Ident(sym) = *self.module.arena.get(object) {
                            out.insert(self.module.interner.resolve(sym).to_string());
                        }
                    }
                    _ => {}
                }
            }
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
            AstNode::While { body, .. } | AstNode::For { body, .. } => {
                self.collect_assigned_vars(body, out);
            }
            AstNode::ExprStmt { expr } => {
                self.collect_assigned_vars(expr, out);
            }
            _ => {}
        }
    }

    fn field_offset(&self, ty: &Type, name: &str) -> Option<(u8, u8)> {
        let id = match ty {
            Type::Struct(id) | Type::ArenaStruct(id) => *id,
            _ => return None,
        };
        let s = self.checked.get_struct(id)?;
        let slots = s.fields.len() as u8;
        let pos = s.fields.iter().position(|f| f.name == name)? as u8;
        Some((pos, slots))
    }

    fn lower_struct_expr(&mut self, expr_id: AstId) -> Result<Option<Vec<ValId>>, String> {
        match *self.module.arena.get(expr_id) {
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                match self.env.get(name) {
                    Some(EnvVal::Struct(vs)) => Ok(Some(vs.clone())),
                    _ => Ok(None),
                }
            }
            AstNode::StructLit { fields, .. } => {
                let id = match self.expr_type(expr_id) {
                    Type::Struct(id) | Type::ArenaStruct(id) => id,
                    _ => return Ok(None),
                };
                let Some(s) = self.checked.get_struct(id) else {
                    return Ok(None);
                };
                let mut vals: Vec<Option<ValId>> = vec![None; s.fields.len()];
                for &fid in self.module.arena.slice(fields) {
                    let AstNode::StructLitField { name, value } = *self.module.arena.get(fid)
                    else {
                        return Ok(None);
                    };
                    let fname = self.module.interner.resolve(name);
                    let Some(pos) = s.fields.iter().position(|f| f.name == fname) else {
                        return Ok(None);
                    };
                    let Some(v) = self.lower_expr(value)? else {
                        return Ok(None);
                    };
                    vals[pos] = Some(v);
                }
                let mut out = Vec::with_capacity(vals.len());
                for v in vals {
                    out.push(match v {
                        Some(id) => id,
                        None => self.emit_const_i64(0),
                    });
                }
                Ok(Some(out))
            }
            AstNode::Call {
                callee,
                args,
                trailing_block: None,
            } => {
                if let AstNode::Ident(sym) = *self.module.arena.get(callee)
                    && self.module.interner.resolve(sym) == "arena_alloc"
                    && let [arg] = self.module.arena.slice(args)
                    && let AstNode::CallArg { value, .. } = *self.module.arena.get(*arg)
                {
                    return self.lower_struct_expr(value);
                }
                self.try_inline_leaf_call_struct(expr_id, callee, args)
            }
            AstNode::Index { object, index } => {
                let Type::DynArray(elem) = self.expr_type(object) else {
                    return Ok(None);
                };
                let Type::Struct(id) = *elem else {
                    return Ok(None);
                };
                let Some(s) = self.checked.get_struct(id) else {
                    return Ok(None);
                };
                let slots = s.fields.len() as u8;
                let Some(arr) = self.lower_expr(object)? else {
                    return Ok(None);
                };
                let Some(idx) = self.lower_expr(index)? else {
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
                    let ft = lower_type(self.checked, &s.fields[off as usize].ty)
                        .unwrap_or(IrType::I64);
                    let v = self
                        .func
                        .push_inst(self.cur_bb, Some(ft), InstOp::LoadOff { ptr, slot_off: off })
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
        if self.terminated {
            return Ok(true);
        }
        match *self.module.arena.get(stmt_id) {
            AstNode::Block { stmts } => {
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
            AstNode::VarDecl { name, init, .. } => {
                let vname = self.module.interner.resolve(name).to_string();
                let ty = self.expr_type(stmt_id);
                let Some(ir_ty) = lower_type(self.checked, &ty) else {
                    return Ok(false);
                };
                if ir_ty.slots() > 1 || matches!(ty, Type::ArenaStruct(_)) {
                    let Some(iid) = init else { return Ok(false) };
                    let Some(vs) = self.lower_struct_expr(iid)? else {
                        return Ok(false);
                    };
                    self.env.insert(vname, EnvVal::Struct(vs));
                    return Ok(true);
                }
                let val = if let Some(iid) = init {
                    let Some(v) = self.lower_expr(iid)? else {
                        return Ok(false);
                    };
                    v
                } else if let Type::DynArray(elem) = &ty {
                    let Some(et) = lower_type(self.checked, elem) else {
                        return Ok(false);
                    };
                    self.func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::ArcHandle),
                            InstOp::ArrayNew {
                                elem_slots: et.slots().max(1),
                            },
                        )
                        .1
                        .unwrap()
                } else {
                    self.emit_const_i64(0)
                };
                self.env.insert(vname, EnvVal::Scalar(val));
                Ok(true)
            }
            AstNode::Assign { target, op, value } => match *self.module.arena.get(target) {
                AstNode::Ident(sym) => {
                    let name = self.module.interner.resolve(sym).to_string();
                    if op == AssignOp::Assign && matches!(self.env.get(&name), Some(EnvVal::Struct(_))) {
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
                        let bin = match op {
                            AssignOp::AddAssign => BinOp::Add,
                            AssignOp::SubAssign => BinOp::Sub,
                            AssignOp::MulAssign => BinOp::Mul,
                            AssignOp::DivAssign => BinOp::Div,
                            AssignOp::RemAssign => BinOp::Rem,
                            AssignOp::Assign => unreachable!(),
                        };
                        let Some(ir_ty) = lower_type(self.checked, &ty) else {
                            return Ok(false);
                        };
                        self.func
                            .push_inst(
                                self.cur_bb,
                                Some(ir_ty),
                                InstOp::BinOp {
                                    op: bin,
                                    lhs,
                                    rhs,
                                    is_float: ty.is_float(),
                                    is_unsigned: ty.is_unsigned_int(),
                                },
                            )
                            .1
                            .unwrap()
                    };
                    self.env.insert(name, EnvVal::Scalar(new_val));
                    Ok(true)
                }
                AstNode::FieldAccess { object, field } if op == AssignOp::Assign => {
                    let AstNode::Ident(sym) = *self.module.arena.get(object) else {
                        return Ok(false);
                    };
                    let oname = self.module.interner.resolve(sym).to_string();
                    let fname = self.module.interner.resolve(field);
                    let obj_ty = self.expr_type(object);
                    let Some((off, _)) = self.field_offset(&obj_ty, fname) else {
                        return Ok(false);
                    };
                    let Some(rhs) = self.lower_expr(value)? else {
                        return Ok(false);
                    };
                    let Some(EnvVal::Struct(mut vs)) = self.env.get(&oname).cloned() else {
                        return Ok(false);
                    };
                    if (off as usize) >= vs.len() {
                        return Ok(false);
                    }
                    vs[off as usize] = rhs;
                    self.env.insert(oname, EnvVal::Struct(vs));
                    Ok(true)
                }
                AstNode::Index { object, index } if op == AssignOp::Assign => {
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
                        let Some(rhs) = self.lower_expr(value)? else {
                            return Ok(false);
                        };
                        self.func.push_inst(
                            self.cur_bb,
                            None,
                            InstOp::ArrSet1 { arr, idx, val: rhs },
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
                _ => Ok(false),
            },
            AstNode::Return { value } => {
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
                self.func.set_term(self.cur_bb, Terminator::Return { vals });
                self.terminated = true;
                Ok(true)
            }
            AstNode::If {
                cond,
                capture: None,
                then_branch,
                else_branch,
            } => {
                let Some(cond_val) = self.lower_expr(cond)? else {
                    return Ok(false);
                };
                let pre_env = self.env.clone();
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
            AstNode::While { cond, body } => {
                // Find all outer variables mutated inside the loop body.
                let mut mutated = HashSet::new();
                self.collect_assigned_vars(body, &mut mutated);
                let mut loop_vars: Vec<String> = mutated
                    .into_iter()
                    .filter(|k| self.env.contains_key(k))
                    .collect();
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
                index: None,
                iter,
                body,
            } => {
                let AstNode::Binary {
                    op: op @ (BinOp::Range | BinOp::RangeInclusive),
                    lhs,
                    rhs,
                } = *self.module.arena.get(iter)
                else {
                    return Ok(false);
                };
                let Some(start_val) = self.lower_expr(lhs)? else {
                    return Ok(false);
                };
                let Some(end_val) = self.lower_expr(rhs)? else {
                    return Ok(false);
                };
                let bname = self.module.interner.resolve(binding).to_string();

                let mut mutated = HashSet::new();
                self.collect_assigned_vars(body, &mut mutated);
                let mut loop_vars: Vec<String> = mutated
                    .into_iter()
                    .filter(|k| self.env.contains_key(k) && k != &bname)
                    .collect();
                loop_vars.sort();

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
                header_env.insert(bname.clone(), EnvVal::Scalar(iv_param));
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
                let cmp_op = if op == BinOp::RangeInclusive {
                    CmpOp::LeI64
                } else {
                    CmpOp::LtI64
                };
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
                if !self.lower_stmt(body)? {
                    return Ok(false);
                }
                if !self.terminated {
                    let next_iv = self
                        .func
                        .push_inst(
                            self.cur_bb,
                            Some(IrType::I64),
                            InstOp::AddI64Imm {
                                lhs: iv_param,
                                imm: 1,
                            },
                        )
                        .1
                        .unwrap();
                    let mut back_args = vec![next_iv];
                    back_args.extend(flatten_vars(&self.env, &loop_vars));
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
                self.env.remove(&bname);
                for (k, ev) in loop_vars.into_iter().zip(exit_env_vals) {
                    self.env.insert(k, ev);
                }
                Ok(true)
            }
            AstNode::Break { value: None } => {
                let Some(lp) = self.loops.last() else {
                    return Ok(false);
                };
                let args: Vec<ValId> = lp
                    .loop_vars
                    .iter()
                    .map(|k| self.env[k].as_scalar().unwrap())
                    .collect();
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
                let args: Vec<ValId> = lp
                    .loop_vars
                    .iter()
                    .map(|k| self.env[k].as_scalar().unwrap())
                    .collect();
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
            AstNode::ExprStmt { expr } => {
                if matches!(*self.module.arena.get(expr), AstNode::If { .. }) {
                    return self.lower_stmt(expr);
                }
                Ok(self.lower_expr(expr)?.is_some())
            }
            _ => Ok(false),
        }
    }

    fn lower_expr(&mut self, expr_id: AstId) -> Result<Option<ValId>, String> {
        match *self.module.arena.get(expr_id) {
            AstNode::IntLit(v) => Ok(Some(self.emit_const_i64(v))),
            AstNode::FloatLit(v) => Ok(self
                .func
                .push_inst(self.cur_bb, Some(IrType::F64), InstOp::ConstF64(v.to_bits()))
                .1),
            AstNode::BoolLit(b) => Ok(self
                .func
                .push_inst(self.cur_bb, Some(IrType::Bool), InstOp::ConstBool(b))
                .1),
            AstNode::Ident(sym) => {
                let name = self.module.interner.resolve(sym);
                Ok(self.env.get(name).and_then(EnvVal::as_scalar))
            }
            AstNode::FieldAccess { object, field } => {
                let fname = self.module.interner.resolve(field);
                let obj_ty = self.expr_type(object);
                let Some((off, slots)) = self.field_offset(&obj_ty, fname) else {
                    return Ok(None);
                };
                // Scalarized local struct field (`item.priority`) -> direct ValId (0 instructions!).
                if let AstNode::Ident(sym) = *self.module.arena.get(object) {
                    let oname = self.module.interner.resolve(sym);
                    if let Some(EnvVal::Struct(vs)) = self.env.get(oname) {
                        return Ok(vs.get(off as usize).copied());
                    }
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
                    let fty = lower_type(self.checked, &self.expr_type(expr_id))
                        .unwrap_or(IrType::I64);
                    return Ok(self
                        .func
                        .push_inst(self.cur_bb, Some(fty), InstOp::LoadOff { ptr, slot_off: off })
                        .1);
                }
                Ok(None)
            }
            AstNode::Unary { op, operand } => {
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
            AstNode::Binary { op, lhs, rhs } => {
                if matches!(op, BinOp::Range | BinOp::RangeInclusive) {
                    return Ok(None);
                }
                if matches!(op, BinOp::And | BinOp::Or) {
                    if !self.is_pure_bool_expr(rhs) {
                        return Ok(None);
                    }
                    let Some(l) = self.lower_expr(lhs)? else {
                        return Ok(None);
                    };
                    let Some(r) = self.lower_expr(rhs)? else {
                        return Ok(None);
                    };
                    let bit = if op == BinOp::And { BinOp::BitAnd } else { BinOp::BitOr };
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
                                    InstOp::AddI64Imm { lhs: l, imm },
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
            AstNode::Index { object, index } => {
                let Type::DynArray(elem) = self.expr_type(object) else {
                    return Ok(None);
                };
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
                    .push_inst(self.cur_bb, Some(et), InstOp::ArrGet1 { arr, idx })
                    .1)
            }
            AstNode::ArrayLit { elems } if elems.is_empty() => {
                let Type::DynArray(elem) = self.expr_type(expr_id) else {
                    return Ok(None);
                };
                let Some(et) = lower_type(self.checked, &elem) else {
                    return Ok(None);
                };
                Ok(self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(IrType::ArcHandle),
                        InstOp::ArrayNew {
                            elem_slots: et.slots().max(1),
                        },
                    )
                    .1)
            }
            AstNode::Call {
                callee,
                args,
                trailing_block: None,
            } => {
                if let AstNode::FieldAccess { object, field } = *self.module.arena.get(callee)
                    && self.module.interner.resolve(field) == "push"
                    && let Type::DynArray(elem) = self.expr_type(object)
                    && let [arg] = self.module.arena.slice(args)
                    && let AstNode::CallArg { value, .. } = *self.module.arena.get(*arg)
                {
                    let Some(arr) = self.lower_expr(object)? else {
                        return Ok(None);
                    };
                    let vals = if matches!(*elem, Type::Struct(_)) {
                        let Some(vs) = self.lower_struct_expr(value)? else {
                            return Ok(None);
                        };
                        vs
                    } else {
                        let Some(v) = self.lower_expr(value)? else {
                            return Ok(None);
                        };
                        vec![v]
                    };
                    self.func.push_inst(self.cur_bb, None, InstOp::ArrayPush { arr, vals });
                    return Ok(Some(self.emit_const_i64(0)));
                }
                if let Some(v) = self.try_inline_leaf_call_scalar(expr_id, callee, args)? {
                    return Ok(Some(v));
                }
                let AstNode::Ident(sym) = *self.module.arena.get(callee) else {
                    return Ok(None);
                };
                let name = self.module.interner.resolve(sym);
                let Some(finfo) = self
                    .checked
                    .functions
                    .iter()
                    .find(|f| f.module == self.mod_id && f.name == name && f.receiver_type.is_none())
                else {
                    return Ok(None);
                };
                let Some(ret_ty) = lower_type(self.checked, &finfo.ret) else {
                    return Ok(None);
                };
                if ret_ty.slots() > 1 {
                    return Ok(None);
                }
                let mut arg_vals = Vec::new();
                for &aid in self.module.arena.slice(args) {
                    let AstNode::CallArg { value, .. } = *self.module.arena.get(aid) else {
                        return Ok(None);
                    };
                    let Some(v) = self.lower_expr(value)? else {
                        return Ok(None);
                    };
                    arg_vals.push(v);
                }
                Ok(self
                    .func
                    .push_inst(
                        self.cur_bb,
                        Some(ret_ty),
                        InstOp::Call {
                            callee: finfo.id,
                            args: arg_vals,
                            ret_slots: ret_ty.slots().max(1),
                        },
                    )
                    .1)
            }
            _ => Ok(None),
        }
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
        let AstNode::Block { stmts } = *self.module.arena.get(body) else {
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
            if !matches!(*self.module.arena.get(sid), AstNode::VarDecl { init: Some(_), .. }) {
                return Ok(None);
            }
        }

        let mut call_env: HashMap<String, EnvVal> = HashMap::new();
        if let Some(rid) = receiver
            && let AstNode::Param { name, .. } = *self.module.arena.get(rid)
            && let Some(ref rty) = f.receiver_type
            && let AstNode::FieldAccess { object, .. } = *self.module.arena.get(callee)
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
            let AstNode::CallArg { value, .. } = *self.module.arena.get(aid) else {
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

fn to_cmp_op(op: BinOp, is_float: bool, is_unsigned: bool, l: ValId, r: ValId) -> Option<(CmpOp, ValId, ValId)> {
    match op {
        BinOp::Eq => Some((if is_float { CmpOp::EqF64 } else { CmpOp::Eq }, l, r)),
        BinOp::Ne => Some((CmpOp::Ne, l, r)),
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
