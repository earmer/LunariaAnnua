use std::collections::HashMap;

use lunaria_compiler::checker::FieldAccessKind;
use lunaria_compiler::{CheckedProgram, FnId, ModuleId, StructKind, Type};
use lunaria_syntax::{
    AssignOp, AstArena, AstId, AstNode, AstRange, BinOp, Interner, Symbol, UnaryOp,
};

use super::value::{HeapObj, OracleOutcome, TrapKind, Val, coerce_val, default_val, vals_equal};

const DEFAULT_MAX_STEPS: usize = 1_000_000;
const DEFAULT_MAX_DEPTH: usize = 96;

#[derive(Clone, Debug)]
enum EvalError {
    Trap(TrapKind),
    Unsupported(String),
}

impl EvalError {
    fn into_outcome(self) -> OracleOutcome {
        match self {
            Self::Trap(k) => OracleOutcome::Trap(k),
            Self::Unsupported(msg) => OracleOutcome::Unsupported(msg),
        }
    }
}

enum Flow {
    Next,
    Break,
    Continue,
    Return(Val),
}

#[derive(Clone)]
enum PlaceRoot {
    Var {
        scope_idx: usize,
        name: String,
    },
    HeapField {
        heap_id: usize,
        field_idx: usize,
    },
    HeapIndex {
        heap_id: usize,
        idx: usize,
    },
    MapEntry {
        heap_id: usize,
        key: Val,
    },
}

struct Place {
    root: PlaceRoot,
    field_path: Vec<usize>,
}

type ScopeStack = Vec<HashMap<String, Val>>;

pub struct Interpreter<'a> {
    arena: &'a AstArena,
    interner: &'a Interner,
    module_id: ModuleId,
    checked: &'a CheckedProgram,
    heap: Vec<HeapObj>,
    globals: HashMap<String, Val>,
    fn_asts: HashMap<FnId, AstId>,
    steps: usize,
    depth: usize,
}

impl<'a> Interpreter<'a> {
    pub fn new(
        arena: &'a AstArena,
        interner: &'a Interner,
        module_id: ModuleId,
        checked: &'a CheckedProgram,
    ) -> Self {
        Self {
            arena,
            interner,
            module_id,
            checked,
            heap: Vec::new(),
            globals: HashMap::new(),
            fn_asts: checked.functions.iter().map(|f| (f.id, f.ast_id)).collect(),
            steps: 0,
            depth: 0,
        }
    }

    pub fn run_main(&mut self, root: AstId, main_id: FnId) -> OracleOutcome {
        let AstNode::Module {
            items,
        } = self.arena.get(root)
        else {
            return OracleOutcome::Unsupported("expected Module root".into());
        };
        let items = self.arena.slice(*items).to_vec();
        if let Err(e) = self.eval_consts(&items) {
            return e.into_outcome();
        }
        match self.call_fn(main_id, Vec::new()) {
            Ok(v) => OracleOutcome::Ok(v),
            Err(e) => e.into_outcome(),
        }
    }

    fn tick(&mut self) -> Result<(), EvalError> {
        self.steps += 1;
        (self.steps <= DEFAULT_MAX_STEPS).then_some(()).ok_or(EvalError::Trap(TrapKind::Fuel))
    }

    fn sym(&self, sym: Symbol) -> &str {
        self.interner.resolve(sym)
    }

    fn expr_ty(&self, id: AstId) -> Option<&Type> {
        self.checked.expr_type(self.module_id, id)
    }

    fn coerce_expr(&mut self, val: Val, src_expr: AstId, target: &Type) -> Result<Val, EvalError> {
        let src_ty = self.checked.expr_type(self.module_id, src_expr);
        coerce_val(val, src_ty, target, self.checked, &mut self.heap)
            .map_err(EvalError::Unsupported)
    }

    fn eval_init(
        &mut self,
        init: Option<AstId>,
        target_ty: Option<&Type>,
        name: &str,
        scopes: &mut ScopeStack,
    ) -> Result<Val, EvalError> {
        match init {
            Some(eid) => {
                let raw = self.eval_expr(eid, scopes)?;
                match target_ty {
                    Some(tty) => self.coerce_expr(raw, eid, tty),
                    None => Ok(raw),
                }
            }
            None => {
                let tty = target_ty
                    .ok_or_else(|| EvalError::Unsupported(format!("missing type for {name}")))?;
                default_val(tty, self.checked, &mut self.heap).map_err(EvalError::Unsupported)
            }
        }
    }

    fn eval_consts(&mut self, items: &[AstId]) -> Result<(), EvalError> {
        let mut empty = Vec::new();
        for &item in items {
            if let AstNode::ConstDecl {
                name,
                ty,
                init,
                ..
            } = self.arena.get(item)
            {
                let name_str = self.sym(*name).to_string();
                let target_ty = self
                    .checked
                    .module_consts
                    .get(&(self.module_id, name_str.clone()))
                    .map(|c| c.ty.clone())
                    .or_else(|| ty.and_then(|t| self.resolve_ast_type(t)));
                let val = self.eval_init(*init, target_ty.as_ref(), &name_str, &mut empty)?;
                self.globals.insert(name_str, val);
            }
        }
        Ok(())
    }

    fn call_fn(&mut self, fn_id: FnId, args: Vec<Val>) -> Result<Val, EvalError> {
        if self.depth >= DEFAULT_MAX_DEPTH {
            return Err(EvalError::Trap(TrapKind::StackOverflow));
        }
        self.tick()?;
        self.depth += 1;
        let res = self.call_fn_inner(fn_id, args);
        self.depth -= 1;
        res
    }

    fn call_fn_inner(&mut self, fn_id: FnId, args: Vec<Val>) -> Result<Val, EvalError> {
        let fn_info = &self.checked.functions[fn_id.0];
        if fn_info.is_host {
            return Err(EvalError::Unsupported("@host IO is outside [CORE]".into()));
        }
        let ret_ty = fn_info.ret.clone();
        let ast_id = *self
            .fn_asts
            .get(&fn_id)
            .ok_or_else(|| EvalError::Unsupported("missing FnDecl".into()))?;
        let AstNode::FnDecl {
            params,
            body,
            ..
        } = self.arena.get(ast_id)
        else {
            return Err(EvalError::Unsupported("expected FnDecl".into()));
        };
        let (param_ids, body_id) = (self.arena.slice(*params).to_vec(), *body);

        let mut frame = vec![HashMap::new()];
        for (pid, aval) in param_ids.into_iter().zip(args) {
            if let AstNode::Param {
                name,
                ..
            } = self.arena.get(pid)
            {
                frame[0].insert(self.sym(*name).to_string(), aval);
            }
        }

        match self.exec_stmt(body_id, &mut frame, &ret_ty)? {
            Flow::Return(v) => Ok(v),
            Flow::Next => Ok(Val::Unit),
            Flow::Break | Flow::Continue => {
                Err(EvalError::Unsupported("break/continue escaped fn".into()))
            }
        }
    }

    fn exec_block(
        &mut self,
        stmts: &[AstId],
        scopes: &mut ScopeStack,
        ret_ty: &Type,
    ) -> Result<Flow, EvalError> {
        scopes.push(HashMap::new());
        let mut flow = Flow::Next;
        for &stmt in stmts {
            match self.exec_stmt(stmt, scopes, ret_ty)? {
                Flow::Next => {}
                other => {
                    flow = other;
                    break;
                }
            }
        }
        scopes.pop();
        Ok(flow)
    }

    fn exec_stmt(
        &mut self,
        id: AstId,
        scopes: &mut ScopeStack,
        ret_ty: &Type,
    ) -> Result<Flow, EvalError> {
        self.tick()?;
        match self.arena.get(id).clone() {
            AstNode::Block {
                stmts,
            } => {
                let ids = self.arena.slice(stmts).to_vec();
                self.exec_block(&ids, scopes, ret_ty)
            }
            AstNode::VarDecl {
                name,
                ty,
                init,
                ..
            } => {
                let name_str = self.sym(name).to_string();
                let target_ty =
                    self.expr_ty(id).cloned().or_else(|| ty.and_then(|t| self.resolve_ast_type(t)));
                let val = self.eval_init(init, target_ty.as_ref(), &name_str, scopes)?;
                if let Some(top) = scopes.last_mut() {
                    top.insert(name_str, val);
                }
                Ok(Flow::Next)
            }
            AstNode::Assign {
                target,
                op,
                value,
            } => {
                self.exec_assign(target, op, value, scopes)?;
                Ok(Flow::Next)
            }
            AstNode::Return {
                value,
            } => {
                let val = match value {
                    Some(eid) => {
                        let raw = self.eval_expr(eid, scopes)?;
                        self.coerce_expr(raw, eid, ret_ty)?
                    }
                    None => Val::Unit,
                };
                Ok(Flow::Return(val))
            }
            AstNode::Break {
                value: None,
            } => Ok(Flow::Break),
            AstNode::Break {
                value: Some(_),
            } => Err(EvalError::Unsupported("valued break is outside [CORE]".into())),
            AstNode::Continue => Ok(Flow::Continue),
            AstNode::ExprStmt {
                expr,
            } => match self.arena.get(expr).clone() {
                AstNode::If {
                    cond,
                    capture,
                    then_branch,
                    else_branch,
                } => self.exec_if(cond, capture, then_branch, else_branch, scopes, ret_ty),
                _ => {
                    let _ = self.eval_expr(expr, scopes)?;
                    Ok(Flow::Next)
                }
            },
            AstNode::If {
                cond,
                capture,
                then_branch,
                else_branch,
            } => self.exec_if(cond, capture, then_branch, else_branch, scopes, ret_ty),
            AstNode::While {
                cond,
                body,
            } => self.exec_while(cond, body, scopes, ret_ty),
            other => Err(EvalError::Unsupported(format!("unsupported stmt: {other:?}"))),
        }
    }

    fn exec_if(
        &mut self,
        cond: AstId,
        capture: Option<Symbol>,
        then_b: AstId,
        else_b: Option<AstId>,
        scopes: &mut ScopeStack,
        ret_ty: &Type,
    ) -> Result<Flow, EvalError> {
        let val = self.eval_expr(cond, scopes)?;
        if let Some(cap) = capture {
            let bound = match val {
                Val::Opt(Some(v)) => Some(*v),
                Val::Opt(None) | Val::Nil | Val::RefStruct(None) => None,
                Val::RefStruct(Some(id)) => Some(Val::RefStruct(Some(id))),
                other => return Err(EvalError::Unsupported(format!("if-capture on {other:?}"))),
            };
            if let Some(v) = bound {
                scopes.push(HashMap::from([(self.sym(cap).to_string(), v)]));
                let flow = self.exec_stmt(then_b, scopes, ret_ty);
                scopes.pop();
                return flow;
            }
        } else {
            let Val::Bool(b) = val else {
                return Err(EvalError::Unsupported("if cond must be bool".into()));
            };
            if b {
                return self.exec_stmt(then_b, scopes, ret_ty);
            }
        }
        match else_b {
            Some(eb) => self.exec_stmt(eb, scopes, ret_ty),
            None => Ok(Flow::Next),
        }
    }

    fn exec_while(
        &mut self,
        cond: AstId,
        body: AstId,
        scopes: &mut ScopeStack,
        ret_ty: &Type,
    ) -> Result<Flow, EvalError> {
        loop {
            self.tick()?;
            let Val::Bool(b) = self.eval_expr(cond, scopes)? else {
                return Err(EvalError::Unsupported("while cond must be bool".into()));
            };
            if !b {
                return Ok(Flow::Next);
            }
            match self.exec_stmt(body, scopes, ret_ty)? {
                Flow::Next | Flow::Continue => {}
                Flow::Break => return Ok(Flow::Next),
                Flow::Return(v) => return Ok(Flow::Return(v)),
            }
        }
    }

    fn exec_assign(
        &mut self,
        target: AstId,
        op: AssignOp,
        value: AstId,
        scopes: &mut ScopeStack,
    ) -> Result<(), EvalError> {
        let target_ty = self.expr_ty(target).cloned();
        if op == AssignOp::Assign {
            let place = self.resolve_place(target, scopes)?;
            let rhs_raw = self.eval_expr(value, scopes)?;
            let rhs = match target_ty {
                Some(ref tty) => self.coerce_expr(rhs_raw, value, tty)?,
                None => rhs_raw,
            };
            self.write_place(&place, rhs, scopes)
        } else {
            let place = self.resolve_place(target, scopes)?;
            let cur = self.read_place(&place, scopes)?;
            let rhs = self.eval_expr(value, scopes)?;
            let bin = match op {
                AssignOp::AddAssign => BinOp::Add,
                AssignOp::SubAssign => BinOp::Sub,
                AssignOp::MulAssign => BinOp::Mul,
                AssignOp::DivAssign => BinOp::Div,
                AssignOp::RemAssign => BinOp::Rem,
                AssignOp::Assign => unreachable!(),
            };
            let next = apply_binary(bin, cur, rhs)?;
            self.write_place(&place, next, scopes)
        }
    }

    fn resolve_place(
        &mut self,
        target: AstId,
        scopes: &mut ScopeStack,
    ) -> Result<Place, EvalError> {
        let (mut chain, mut cur) = (Vec::new(), target);
        let (mut root, mut field_path) = loop {
            match self.arena.get(cur) {
                AstNode::Ident(sym) => {
                    let name = self.sym(*sym).to_string();
                    let scope_idx =
                        scopes.iter().rposition(|s| s.contains_key(&name)).ok_or_else(|| {
                            EvalError::Unsupported(format!("cannot assign to {name}"))
                        })?;
                    break (
                        PlaceRoot::Var {
                            scope_idx,
                            name,
                        },
                        Vec::new(),
                    );
                }
                AstNode::FieldAccess {
                    object,
                    ..
                }
                | AstNode::Index {
                    object,
                    ..
                } => {
                    chain.push(cur);
                    cur = *object;
                }
                _ => {
                    let first = chain
                        .pop()
                        .ok_or_else(|| EvalError::Unsupported("invalid assign target".into()))?;
                    let base = self.eval_expr(cur, scopes)?;
                    break (self.step_into_heap(base, first, scopes)?, Vec::new());
                }
            }
        };
        for &access_id in chain.iter().rev() {
            let cur_val = self.read_place(
                &Place {
                    root: root.clone(),
                    field_path: field_path.clone(),
                },
                scopes,
            )?;
            if matches!(cur_val, Val::Struct { .. }) {
                let Some(FieldAccessKind::StructField {
                    struct_ty,
                    field,
                }) = self.checked.field_access_kind(self.module_id, access_id).cloned()
                else {
                    return Err(EvalError::Unsupported("expected struct field access".into()));
                };
                field_path.push(self.field_index(&struct_ty, &field)?);
            } else {
                root = self.step_into_heap(cur_val, access_id, scopes)?;
                field_path.clear();
            }
        }
        Ok(Place {
            root,
            field_path,
        })
    }

    fn step_into_heap(
        &mut self,
        base: Val,
        access_id: AstId,
        scopes: &mut ScopeStack,
    ) -> Result<PlaceRoot, EvalError> {
        match self.arena.get(access_id).clone() {
            AstNode::FieldAccess {
                ..
            } => {
                let Some(FieldAccessKind::StructField {
                    struct_ty,
                    field,
                }) = self.checked.field_access_kind(self.module_id, access_id).cloned()
                else {
                    return Err(EvalError::Unsupported("invalid field assign target".into()));
                };
                let fidx = self.field_index(&struct_ty, &field)?;
                match base {
                    Val::RefStruct(Some(heap_id)) => Ok(PlaceRoot::HeapField {
                        heap_id,
                        field_idx: fidx,
                    }),
                    Val::RefStruct(None) => Err(EvalError::Trap(TrapKind::TrapNull)),
                    other => {
                        Err(EvalError::Unsupported(format!("expected ref handle, got {other:?}")))
                    }
                }
            }
            AstNode::Index {
                index,
                ..
            } => {
                let idx_val = self.eval_expr(index, scopes)?;
                match base {
                    Val::Array(heap_id) => Ok(PlaceRoot::HeapIndex {
                        heap_id,
                        idx: self.check_arr_idx(heap_id, &idx_val)?,
                    }),
                    Val::Map(heap_id) => Ok(PlaceRoot::MapEntry {
                        heap_id,
                        key: idx_val,
                    }),
                    other => Err(EvalError::Unsupported(format!("cannot index-assign {other:?}"))),
                }
            }
            _ => Err(EvalError::Unsupported("invalid place node".into())),
        }
    }

    fn read_place(&mut self, place: &Place, scopes: &ScopeStack) -> Result<Val, EvalError> {
        let mut cur = match &place.root {
            PlaceRoot::Var {
                scope_idx,
                name,
            } => scopes[*scope_idx][name].clone(),
            PlaceRoot::HeapField {
                heap_id,
                field_idx,
            } => match &self.heap[*heap_id] {
                HeapObj::Struct {
                    fields,
                    ..
                } => fields[*field_idx].clone(),
                _ => return Err(EvalError::Unsupported("expected heap struct".into())),
            },
            PlaceRoot::HeapIndex {
                heap_id,
                idx,
            } => match &self.heap[*heap_id] {
                HeapObj::Array(v) => {
                    v.get(*idx).cloned().ok_or(EvalError::Trap(TrapKind::TrapOob))?
                }
                _ => return Err(EvalError::Unsupported("expected heap array".into())),
            },
            PlaceRoot::MapEntry {
                heap_id,
                key,
            } => self.read_map_entry(*heap_id, key)?,
        };
        for &fidx in &place.field_path {
            cur = match cur {
                Val::Struct {
                    fields,
                    ..
                } => fields[fidx].clone(),
                _ => return Err(EvalError::Unsupported("expected value struct".into())),
            };
        }
        Ok(cur)
    }

    fn write_place(
        &mut self,
        place: &Place,
        val: Val,
        scopes: &mut ScopeStack,
    ) -> Result<(), EvalError> {
        let written = if place.field_path.is_empty() {
            val
        } else {
            let mut container = self.read_place(
                &Place {
                    root: place.root.clone(),
                    field_path: Vec::new(),
                },
                scopes,
            )?;
            set_nested_field(&mut container, &place.field_path, val)?;
            container
        };
        match &place.root {
            PlaceRoot::Var {
                scope_idx,
                name,
            } => {
                scopes[*scope_idx].insert(name.clone(), written);
            }
            PlaceRoot::HeapField {
                heap_id,
                field_idx,
            } => match &mut self.heap[*heap_id] {
                HeapObj::Struct {
                    fields,
                    ..
                } => fields[*field_idx] = written,
                _ => return Err(EvalError::Unsupported("expected heap struct".into())),
            },
            PlaceRoot::HeapIndex {
                heap_id,
                idx,
            } => match &mut self.heap[*heap_id] {
                HeapObj::Array(v) if *idx < v.len() => v[*idx] = written,
                HeapObj::Array(_) => return Err(EvalError::Trap(TrapKind::TrapOob)),
                _ => return Err(EvalError::Unsupported("expected heap array".into())),
            },
            PlaceRoot::MapEntry {
                heap_id,
                key,
            } => {
                let kh = key
                    .to_map_key()
                    .ok_or_else(|| EvalError::Unsupported("invalid map key".into()))?;
                self.heap[*heap_id].map_insert(key.clone(), kh, written);
            }
        }
        Ok(())
    }

    fn eval_expr(&mut self, id: AstId, scopes: &mut ScopeStack) -> Result<Val, EvalError> {
        self.tick()?;
        match self.arena.get(id).clone() {
            AstNode::IntLit(raw) => Ok(match self.expr_ty(id) {
                Some(Type::F64) => Val::F64(raw as f64),
                _ => Val::I64(raw),
            }),
            AstNode::FloatLit(x) => Ok(Val::F64(x)),
            AstNode::StrLit(sym) => Ok(Val::Str(self.sym(sym).to_string())),
            AstNode::BoolLit(b) => Ok(Val::Bool(b)),
            AstNode::NilLit => Ok(match self.expr_ty(id) {
                Some(Type::Optional(_)) => Val::Opt(None),
                Some(Type::RefStruct(_)) => Val::RefStruct(None),
                _ => Val::Nil,
            }),
            AstNode::Ident(sym) => {
                let name = self.sym(sym);
                scopes
                    .iter()
                    .rev()
                    .find_map(|s| s.get(name).cloned())
                    .or_else(|| self.globals.get(name).cloned())
                    .ok_or_else(|| EvalError::Unsupported(format!("unresolved ident: {name}")))
            }
            AstNode::Unary {
                op,
                operand,
            } => apply_unary(op, self.eval_expr(operand, scopes)?),
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => self.eval_binary(id, op, lhs, rhs, scopes),
            AstNode::Cast {
                expr,
                ty,
            } => {
                let val = self.eval_expr(expr, scopes)?;
                let target = self
                    .expr_ty(id)
                    .cloned()
                    .or_else(|| self.resolve_ast_type(ty))
                    .ok_or_else(|| EvalError::Unsupported("missing cast target".into()))?;
                cast_val(val, &target)
            }
            AstNode::StructLit {
                fields,
                ..
            } => self.eval_struct_lit(id, fields, scopes),
            AstNode::ArrayLit {
                elems,
            } => self.eval_array_lit(id, elems, scopes),
            AstNode::MapLit {
                entries,
            } => self.eval_map_lit(id, entries, scopes),
            AstNode::FieldAccess {
                object,
                field,
            } => self.eval_field_access(id, object, field, scopes),
            AstNode::Index {
                object,
                index,
            } => self.eval_index(object, index, scopes),
            AstNode::Call {
                callee,
                args,
                trailing_block,
            } => {
                if trailing_block.is_some() {
                    return Err(EvalError::Unsupported("trailing block is outside [CORE]".into()));
                }
                self.eval_call(id, callee, args, scopes)
            }
            AstNode::If {
                ..
            } => Err(EvalError::Unsupported("if expression outside [CORE]".into())),
            other => Err(EvalError::Unsupported(format!("expr outside [CORE]: {other:?}"))),
        }
    }

    fn eval_binary(
        &mut self,
        id: AstId,
        op: BinOp,
        lhs: AstId,
        rhs: AstId,
        scopes: &mut ScopeStack,
    ) -> Result<Val, EvalError> {
        match op {
            BinOp::And => match self.eval_expr(lhs, scopes)? {
                Val::Bool(false) => Ok(Val::Bool(false)),
                Val::Bool(true) => self.eval_expr(rhs, scopes),
                _ => Err(EvalError::Unsupported("and requires bool".into())),
            },
            BinOp::Or => match self.eval_expr(lhs, scopes)? {
                Val::Bool(true) => Ok(Val::Bool(true)),
                Val::Bool(false) => self.eval_expr(rhs, scopes),
                _ => Err(EvalError::Unsupported("or requires bool".into())),
            },
            BinOp::Coalesce => {
                let l = self.eval_expr(lhs, scopes)?;
                let res_ty = self.expr_ty(id).cloned();
                match l {
                    Val::Opt(Some(inner)) => Ok(if matches!(res_ty, Some(Type::Optional(_))) {
                        Val::Opt(Some(inner))
                    } else {
                        *inner
                    }),
                    Val::RefStruct(Some(hid)) => Ok(Val::RefStruct(Some(hid))),
                    Val::Opt(None) | Val::RefStruct(None) | Val::Nil => {
                        let r = self.eval_expr(rhs, scopes)?;
                        match res_ty {
                            Some(ref tty) => self.coerce_expr(r, rhs, tty),
                            None => Ok(r),
                        }
                    }
                    other => Err(EvalError::Unsupported(format!("coalesce on {other:?}"))),
                }
            }
            _ => {
                let l = self.eval_expr(lhs, scopes)?;
                let r = self.eval_expr(rhs, scopes)?;
                apply_binary(op, l, r)
            }
        }
    }

    fn eval_struct_lit(
        &mut self,
        id: AstId,
        fields: AstRange,
        scopes: &mut ScopeStack,
    ) -> Result<Val, EvalError> {
        let type_id = match self.expr_ty(id).cloned() {
            Some(Type::Struct(tid) | Type::RefStruct(tid)) => tid,
            other => return Err(EvalError::Unsupported(format!("bad struct lit type: {other:?}"))),
        };
        let mut provided = HashMap::new();
        for f_id in self.arena.slice(fields).to_vec() {
            let AstNode::StructLitField {
                name,
                value,
            } = *self.arena.get(f_id)
            else {
                return Err(EvalError::Unsupported("expected StructLitField".into()));
            };
            let v = self.eval_expr(value, scopes)?;
            provided.insert(self.sym(name).to_string(), (v, value));
        }
        let info = self
            .checked
            .get_struct(type_id)
            .ok_or_else(|| EvalError::Unsupported("missing struct".into()))?
            .clone();
        let mut out_fields = Vec::with_capacity(info.fields.len());
        for f in &info.fields {
            let fv = match provided.remove(&f.name) {
                Some((raw, src_expr)) => self.coerce_expr(raw, src_expr, &f.ty)?,
                None => default_val(&f.ty, self.checked, &mut self.heap)
                    .map_err(EvalError::Unsupported)?,
            };
            out_fields.push(fv);
        }
        match info.kind {
            StructKind::Value => Ok(Val::Struct {
                type_id,
                fields: out_fields,
            }),
            StructKind::Ref => {
                let hid = self.heap.len();
                self.heap.push(HeapObj::Struct {
                    fields: out_fields,
                });
                Ok(Val::RefStruct(Some(hid)))
            }
        }
    }

    fn eval_array_lit(
        &mut self,
        id: AstId,
        elems: AstRange,
        scopes: &mut ScopeStack,
    ) -> Result<Val, EvalError> {
        let arr_ty = self.expr_ty(id).cloned();
        let elem_ty = match &arr_ty {
            Some(Type::DynArray(inner)) => Some((**inner).clone()),
            _ => None,
        };
        let mut vals = Vec::new();
        for eid in self.arena.slice(elems).to_vec() {
            let raw = self.eval_expr(eid, scopes)?;
            vals.push(match elem_ty {
                Some(ref ety) => self.coerce_expr(raw, eid, ety)?,
                None => raw,
            });
        }
        let hid = self.heap.len();
        self.heap.push(HeapObj::Array(vals));
        Ok(Val::Array(hid))
    }

    fn eval_map_lit(
        &mut self,
        id: AstId,
        entries: AstRange,
        scopes: &mut ScopeStack,
    ) -> Result<Val, EvalError> {
        let Some(Type::Map(k_ty, v_ty)) = self.expr_ty(id).cloned() else {
            return Err(EvalError::Unsupported("expected map type".into()));
        };
        let mut map_obj = HeapObj::Map {
            val_ty: (*v_ty).clone(),
            entries: Vec::new(),
            index: HashMap::new(),
        };
        for eid in self.arena.slice(entries).to_vec() {
            let AstNode::MapEntry {
                key,
                value,
            } = *self.arena.get(eid)
            else {
                return Err(EvalError::Unsupported("expected MapEntry".into()));
            };
            let k_raw = self.eval_expr(key, scopes)?;
            let k = self.coerce_expr(k_raw, key, &k_ty)?;
            let v_raw = self.eval_expr(value, scopes)?;
            let v = self.coerce_expr(v_raw, value, &v_ty)?;
            let kh =
                k.to_map_key().ok_or_else(|| EvalError::Unsupported("invalid map key".into()))?;
            map_obj.map_insert(k, kh, v);
        }
        let hid = self.heap.len();
        self.heap.push(map_obj);
        Ok(Val::Map(hid))
    }

    fn eval_field_access(
        &mut self,
        id: AstId,
        object: AstId,
        field: Symbol,
        scopes: &mut ScopeStack,
    ) -> Result<Val, EvalError> {
        let Some(kind) = self.checked.field_access_kind(self.module_id, id).cloned() else {
            return Err(EvalError::Unsupported(format!("unsupported .{}", self.sym(field))));
        };
        match kind {
            FieldAccessKind::BuiltinLen => {
                let obj = self.eval_expr(object, scopes)?;
                self.collection_len(&obj).map(Val::I64)
            }
            FieldAccessKind::StructField {
                struct_ty,
                field,
            } => {
                let obj = self.eval_expr(object, scopes)?;
                let fidx = self.field_index(&struct_ty, &field)?;
                match obj {
                    Val::Struct {
                        fields,
                        ..
                    } => Ok(fields[fidx].clone()),
                    Val::RefStruct(Some(hid)) => match &self.heap[hid] {
                        HeapObj::Struct {
                            fields,
                            ..
                        } => Ok(fields[fidx].clone()),
                        _ => Err(EvalError::Unsupported("expected heap struct".into())),
                    },
                    Val::RefStruct(None) => Err(EvalError::Trap(TrapKind::TrapNull)),
                    other => Err(EvalError::Unsupported(format!("field access on {other:?}"))),
                }
            }
        }
    }

    fn eval_index(
        &mut self,
        object: AstId,
        index: AstId,
        scopes: &mut ScopeStack,
    ) -> Result<Val, EvalError> {
        let obj = self.eval_expr(object, scopes)?;
        let idx_val = self.eval_expr(index, scopes)?;
        match obj {
            Val::Array(hid) => {
                let idx = self.check_arr_idx(hid, &idx_val)?;
                match &self.heap[hid] {
                    HeapObj::Array(v) => Ok(v[idx].clone()),
                    _ => unreachable!(),
                }
            }
            Val::Map(hid) => self.read_map_entry(hid, &idx_val),
            other => Err(EvalError::Unsupported(format!("cannot index {other:?}"))),
        }
    }

    fn check_arr_idx(&self, hid: usize, idx_val: &Val) -> Result<usize, EvalError> {
        let HeapObj::Array(v) = &self.heap[hid] else {
            return Err(EvalError::Unsupported("expected array".into()));
        };
        check_seq_idx(idx_val, v.len())
    }

    fn read_map_entry(&mut self, hid: usize, key: &Val) -> Result<Val, EvalError> {
        let kh =
            key.to_map_key().ok_or_else(|| EvalError::Unsupported("invalid map key".into()))?;
        if let Some(v) = self.heap[hid].map_get(&kh).cloned() {
            Ok(v)
        } else {
            let HeapObj::Map {
                val_ty,
                ..
            } = &self.heap[hid]
            else {
                return Err(EvalError::Unsupported("expected map".into()));
            };
            let vty = val_ty.clone();
            default_val(&vty, self.checked, &mut self.heap).map_err(EvalError::Unsupported)
        }
    }

    fn eval_call(
        &mut self,
        id: AstId,
        callee: AstId,
        args: AstRange,
        scopes: &mut ScopeStack,
    ) -> Result<Val, EvalError> {
        let arg_ids = self.arena.slice(args).to_vec();
        if let Some(fn_id) = self.checked.call_targets.get(&(self.module_id, id)).copied() {
            let fn_info = self.checked.functions[fn_id.0].clone();
            let mut evaled = Vec::with_capacity(arg_ids.len());
            for (idx, aid) in arg_ids.iter().enumerate() {
                let AstNode::CallArg {
                    value,
                    ..
                } = *self.arena.get(*aid)
                else {
                    return Err(EvalError::Unsupported("expected CallArg".into()));
                };
                let param = fn_info
                    .params
                    .get(idx)
                    .ok_or_else(|| EvalError::Unsupported("too many call arguments".into()))?;
                let raw = self.eval_expr(value, scopes)?;
                evaled.push(self.coerce_expr(raw, value, &param.ty)?);
            }
            if evaled.len() != fn_info.params.len() {
                return Err(EvalError::Unsupported("missing call arguments".into()));
            }
            return self.call_fn(fn_id, evaled);
        }

        match self.arena.get(callee).clone() {
            AstNode::Ident(sym) => match self.sym(sym) {
                "len" => {
                    let v = self.eval_expr(single_call_arg(self.arena, &arg_ids)?, scopes)?;
                    self.collection_len(&v).map(Val::I64)
                }
                other => Err(EvalError::Unsupported(format!("call outside [CORE]: {other}"))),
            },
            AstNode::FieldAccess {
                object,
                field,
            } => {
                let recv = self.eval_expr(object, scopes)?;
                let mname = self.sym(field).to_string();
                match (recv, mname.as_str()) {
                    (v @ (Val::Str(_) | Val::Array(_) | Val::Map(_)), "len")
                        if arg_ids.is_empty() =>
                    {
                        self.collection_len(&v).map(Val::I64)
                    }
                    (Val::Str(s), "slice") if arg_ids.len() == 2 => {
                        let lo = self
                            .eval_expr(call_arg_expr(self.arena, arg_ids[0])?, scopes)?
                            .as_i64()
                            .ok_or_else(|| EvalError::Unsupported("slice lo must be int".into()))?;
                        let hi = self
                            .eval_expr(call_arg_expr(self.arena, arg_ids[1])?, scopes)?
                            .as_i64()
                            .ok_or_else(|| EvalError::Unsupported("slice hi must be int".into()))?;
                        if lo < 0
                            || hi < 0
                            || lo > hi
                            || (hi as usize) > s.len()
                            || !s.is_char_boundary(lo as usize)
                            || !s.is_char_boundary(hi as usize)
                        {
                            return Err(EvalError::Trap(TrapKind::TrapOob));
                        }
                        Ok(Val::Str(s[lo as usize..hi as usize].to_string()))
                    }
                    (Val::Array(hid), "push") if arg_ids.len() == 1 => {
                        let v_expr = call_arg_expr(self.arena, arg_ids[0])?;
                        let raw = self.eval_expr(v_expr, scopes)?;
                        let v = match self.expr_ty(object).cloned() {
                            Some(Type::DynArray(inner)) => self.coerce_expr(raw, v_expr, &inner)?,
                            _ => raw,
                        };
                        match &mut self.heap[hid] {
                            HeapObj::Array(vec) => vec.push(v),
                            _ => return Err(EvalError::Unsupported("expected array".into())),
                        }
                        Ok(Val::Unit)
                    }
                    (Val::Map(hid), "get") if arg_ids.len() == 1 => {
                        let k = self.eval_expr(call_arg_expr(self.arena, arg_ids[0])?, scopes)?;
                        let kh = k
                            .to_map_key()
                            .ok_or_else(|| EvalError::Unsupported("invalid map key".into()))?;
                        Ok(Val::Opt(self.heap[hid].map_get(&kh).cloned().map(Box::new)))
                    }
                    _ => Err(EvalError::Unsupported(format!("method outside [CORE]: .{mname}"))),
                }
            }
            _ => Err(EvalError::Unsupported("unsupported call target".into())),
        }
    }

    fn collection_len(&self, val: &Val) -> Result<i64, EvalError> {
        match val {
            Val::Str(s) => Ok(s.len() as i64),
            Val::Array(hid) => match &self.heap[*hid] {
                HeapObj::Array(v) => Ok(v.len() as i64),
                _ => Err(EvalError::Unsupported("expected array".into())),
            },
            Val::Map(hid) => match &self.heap[*hid] {
                HeapObj::Map {
                    entries,
                    ..
                } => Ok(entries.len() as i64),
                _ => Err(EvalError::Unsupported("expected map".into())),
            },
            other => Err(EvalError::Unsupported(format!(".len on {other:?}"))),
        }
    }

    fn field_index(&self, struct_ty: &Type, field: &str) -> Result<usize, EvalError> {
        let tid = match struct_ty {
            Type::Struct(id) | Type::RefStruct(id) => *id,
            _ => return Err(EvalError::Unsupported("expected struct type".into())),
        };
        self.checked
            .get_struct(tid)
            .and_then(|info| info.fields.iter().position(|f| f.name == field))
            .ok_or_else(|| EvalError::Unsupported(format!("missing field {field}")))
    }

    fn resolve_ast_type(&self, id: AstId) -> Option<Type> {
        if let Some(t) = self.expr_ty(id) {
            return Some(t.clone());
        }
        match self.arena.get(id) {
            AstNode::TypeNamed {
                path,
            } => {
                let [first] = self.arena.slice(*path) else {
                    return None;
                };
                let AstNode::Ident(sym) = *self.arena.get(*first) else {
                    return None;
                };
                match self.sym(sym) {
                    "unit" | "void" => Some(Type::Unit),
                    "bool" => Some(Type::Bool),
                    "i64" => Some(Type::I64),
                    "f64" => Some(Type::F64),
                    "str" => Some(Type::Str),
                    other => {
                        self.checked.module_types.get(&(self.module_id, other.to_string())).cloned()
                    }
                }
            }
            AstNode::TypeOptional {
                inner,
            } => Some(Type::Optional(Box::new(self.resolve_ast_type(*inner)?))),
            AstNode::TypeDynArray {
                elem,
            } => Some(Type::DynArray(Box::new(self.resolve_ast_type(*elem)?))),
            AstNode::TypeMap {
                key,
                value,
            } => Some(Type::Map(
                Box::new(self.resolve_ast_type(*key)?),
                Box::new(self.resolve_ast_type(*value)?),
            )),
            _ => None,
        }
    }
}

fn apply_binary(op: BinOp, l: Val, r: Val) -> Result<Val, EvalError> {
    match op {
        BinOp::Eq => vals_equal(&l, &r).map(Val::Bool).map_err(EvalError::Unsupported),
        BinOp::Ne => vals_equal(&l, &r).map(|b| Val::Bool(!b)).map_err(EvalError::Unsupported),
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Rem => match (l, r) {
            (Val::Str(a), Val::Str(b)) if op == BinOp::Add => Ok(Val::Str(format!("{a}{b}"))),
            (Val::I64(a), Val::I64(b)) => Ok(Val::I64(match op {
                BinOp::Add => a.wrapping_add(b),
                BinOp::Sub => a.wrapping_sub(b),
                BinOp::Mul => a.wrapping_mul(b),
                BinOp::Div if b == 0 => return Err(EvalError::Trap(TrapKind::TrapOob)),
                BinOp::Div => a.wrapping_div(b),
                BinOp::Rem if b == 0 => return Err(EvalError::Trap(TrapKind::TrapOob)),
                BinOp::Rem => a.wrapping_rem(b),
                _ => unreachable!(),
            })),
            (Val::F64(a), Val::F64(b)) => Ok(Val::F64(match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div => a / b,
                BinOp::Rem => a % b,
                _ => unreachable!(),
            })),
            (lv, rv) => {
                Err(EvalError::Unsupported(format!("arith mismatch: {lv:?} {op:?} {rv:?}")))
            }
        },
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => {
            let s =
                r.as_i64().ok_or_else(|| EvalError::Unsupported("shift rhs must be int".into()))?;
            let sh = (s & 63) as u32;
            match l {
                Val::I64(a) => Ok(Val::I64(match op {
                    BinOp::BitAnd => a & s,
                    BinOp::BitOr => a | s,
                    BinOp::BitXor => a ^ s,
                    BinOp::Shl => a.wrapping_shl(sh),
                    BinOp::Shr => a.wrapping_shr(sh),
                    _ => unreachable!(),
                })),
                _ => Err(EvalError::Unsupported("invalid bitwise operand".into())),
            }
        }
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => match (l, r) {
            (Val::I64(a), Val::I64(b)) => Ok(Val::Bool(cmp_ord(op, &a, &b))),
            (Val::F64(a), Val::F64(b)) => Ok(Val::Bool(cmp_ord(op, &a, &b))),
            (Val::Str(a), Val::Str(b)) => Ok(Val::Bool(cmp_ord(op, &a, &b))),
            (lv, rv) => Err(EvalError::Unsupported(format!("cmp mismatch: {lv:?} {op:?} {rv:?}"))),
        },
        _ => Err(EvalError::Unsupported(format!("unsupported op: {op:?}"))),
    }
}

fn check_seq_idx(idx_val: &Val, len: usize) -> Result<usize, EvalError> {
    let i = idx_val.as_i64().ok_or_else(|| EvalError::Unsupported("index must be int".into()))?;
    if i < 0 || (i as usize) >= len {
        Err(EvalError::Trap(TrapKind::TrapOob))
    } else {
        Ok(i as usize)
    }
}

fn cmp_ord<T: PartialOrd>(op: BinOp, a: &T, b: &T) -> bool {
    match op {
        BinOp::Lt => a < b,
        BinOp::Le => a <= b,
        BinOp::Gt => a > b,
        BinOp::Ge => a >= b,
        _ => unreachable!(),
    }
}

fn single_call_arg(arena: &AstArena, args: &[AstId]) -> Result<AstId, EvalError> {
    if args.len() != 1 {
        return Err(EvalError::Unsupported("expected 1 argument".into()));
    }
    call_arg_expr(arena, args[0])
}

fn call_arg_expr(arena: &AstArena, arg_id: AstId) -> Result<AstId, EvalError> {
    match arena.get(arg_id) {
        AstNode::CallArg {
            value,
            ..
        } => Ok(*value),
        _ => Err(EvalError::Unsupported("expected CallArg".into())),
    }
}

fn set_nested_field(container: &mut Val, path: &[usize], val: Val) -> Result<(), EvalError> {
    let mut cur = container;
    for &fidx in &path[..path.len() - 1] {
        cur = match cur {
            Val::Struct {
                fields,
                ..
            } => &mut fields[fidx],
            _ => return Err(EvalError::Unsupported("expected value struct".into())),
        };
    }
    match cur {
        Val::Struct {
            fields,
            ..
        } => {
            fields[*path.last().unwrap()] = val;
            Ok(())
        }
        _ => Err(EvalError::Unsupported("expected value struct".into())),
    }
}

fn apply_unary(op: UnaryOp, v: Val) -> Result<Val, EvalError> {
    match (op, v) {
        (UnaryOp::Neg, Val::I64(n)) => Ok(Val::I64(n.wrapping_neg())),
        (UnaryOp::Neg, Val::F64(x)) => Ok(Val::F64(-x)),
        (UnaryOp::Not, Val::Bool(b)) => Ok(Val::Bool(!b)),
        (UnaryOp::BitNot, Val::I64(n)) => Ok(Val::I64(!n)),
        (op, val) => Err(EvalError::Unsupported(format!("bad unary {op:?} on {val:?}"))),
    }
}

fn cast_val(val: Val, target: &Type) -> Result<Val, EvalError> {
    match target {
        Type::I64 => Ok(Val::I64(to_i64(&val)?)),
        Type::F64 => Ok(Val::F64(to_f64(&val)?)),
        Type::Bool => Ok(Val::Bool(match val {
            Val::Bool(b) => b,
            Val::I64(n) => n != 0,
            Val::F64(x) => !x.is_nan() && x != 0.0,
            other => return Err(EvalError::Unsupported(format!("cast {other:?} as bool"))),
        })),
        other => Err(EvalError::Unsupported(format!("cast target outside [CORE]: {other}"))),
    }
}

fn to_f64(val: &Val) -> Result<f64, EvalError> {
    match val {
        Val::F64(x) => Ok(*x),
        Val::I64(n) => Ok(*n as f64),
        Val::Bool(b) => Ok(if *b {
            1.0
        } else {
            0.0
        }),
        other => Err(EvalError::Unsupported(format!("cast {other:?} as f64"))),
    }
}

fn to_i64(val: &Val) -> Result<i64, EvalError> {
    match val {
        Val::I64(n) => Ok(*n),
        Val::F64(x) => Ok(if x.is_nan() {
            0
        } else if *x >= 9223372036854775808.0 {
            i64::MAX
        } else if *x <= -9223372036854775808.0 {
            i64::MIN
        } else {
            *x as i64
        }),
        Val::Bool(b) => Ok(i64::from(*b)),
        other => Err(EvalError::Unsupported(format!("cast {other:?} as int"))),
    }
}
