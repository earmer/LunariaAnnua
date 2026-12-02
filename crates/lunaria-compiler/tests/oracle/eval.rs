use std::collections::HashMap;

use lunaria_compiler::checker::FieldAccessKind;
use lunaria_compiler::{CheckedProgram, FnId, ModuleId, StructKind, Type, TypeDefId};
use lunaria_syntax::{
    AssignOp, AstArena, AstId, AstNode, AstRange, BinOp, Interner, Symbol, UnaryOp,
};

use super::fmt::format_val;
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
        match self.call_fn(main_id, None, Vec::new()) {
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

    fn call_fn(
        &mut self,
        fn_id: FnId,
        recv: Option<Val>,
        args: Vec<Val>,
    ) -> Result<Val, EvalError> {
        if self.depth >= DEFAULT_MAX_DEPTH {
            return Err(EvalError::Trap(TrapKind::StackOverflow));
        }
        self.tick()?;
        self.depth += 1;
        let res = self.call_fn_inner(fn_id, recv, args);
        self.depth -= 1;
        res
    }

    fn call_fn_inner(
        &mut self,
        fn_id: FnId,
        recv: Option<Val>,
        args: Vec<Val>,
    ) -> Result<Val, EvalError> {
        let fn_info = &self.checked.functions[fn_id.0];
        if fn_info.direct_host_io {
            return Err(EvalError::Unsupported("@host IO is outside [CORE]".into()));
        }
        let ret_ty = fn_info.ret.clone();
        let ast_id = *self
            .fn_asts
            .get(&fn_id)
            .ok_or_else(|| EvalError::Unsupported("missing FnDecl".into()))?;
        let AstNode::FnDecl {
            receiver,
            params,
            body,
            ..
        } = self.arena.get(ast_id)
        else {
            return Err(EvalError::Unsupported("expected FnDecl".into()));
        };
        let (recv_ast, param_ids, body_id) = (*receiver, self.arena.slice(*params).to_vec(), *body);

        let mut frame = vec![HashMap::new()];
        if let (Some(rval), Some(rnode)) = (recv, recv_ast) {
            let rname = match self.arena.get(rnode) {
                AstNode::Param {
                    name,
                    ..
                } => self.sym(*name).to_string(),
                _ => "self".to_string(),
            };
            frame[0].insert(rname, rval);
        }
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
                AstNode::Match {
                    scrutinee,
                    arms,
                } => self.exec_match(scrutinee, arms, scopes, ret_ty),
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
            AstNode::For {
                index,
                binding,
                iter,
                body,
            } => self.exec_for(index, binding, iter, body, scopes, ret_ty),
            AstNode::Match {
                scrutinee,
                arms,
            } => self.exec_match(scrutinee, arms, scopes, ret_ty),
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

    fn run_iter_step(
        &mut self,
        vars: Vec<(String, Val)>,
        body: AstId,
        scopes: &mut ScopeStack,
        ret_ty: &Type,
    ) -> Result<Option<Flow>, EvalError> {
        self.tick()?;
        scopes.push(vars.into_iter().collect());
        let flow = self.exec_stmt(body, scopes, ret_ty)?;
        scopes.pop();
        Ok(match flow {
            Flow::Next | Flow::Continue => None,
            Flow::Break => Some(Flow::Next),
            Flow::Return(v) => Some(Flow::Return(v)),
        })
    }

    fn exec_for(
        &mut self,
        index: Option<Symbol>,
        binding: Symbol,
        iter: AstId,
        body: AstId,
        scopes: &mut ScopeStack,
        ret_ty: &Type,
    ) -> Result<Flow, EvalError> {
        let idx_name = index.map(|s| self.sym(s).to_string());
        let bind_name = self.sym(binding).to_string();

        if let AstNode::Binary {
            op: op @ (BinOp::Range | BinOp::RangeInclusive),
            lhs,
            rhs,
        } = *self.arena.get(iter)
        {
            let lo = self.eval_expr(lhs, scopes)?;
            let hi = self.eval_expr(rhs, scopes)?;
            let mut rng = RangeStep::new(lo, hi, op == BinOp::RangeInclusive)?;
            let mut count = 0i64;
            while let Some(v) = rng.next() {
                let mut vars = vec![(bind_name.clone(), v)];
                if let Some(ref iname) = idx_name {
                    vars.push((iname.clone(), Val::I64(count)));
                }
                if let Some(flow) = self.run_iter_step(vars, body, scopes, ret_ty)? {
                    return Ok(flow);
                }
                count = count.wrapping_add(1);
            }
            return Ok(Flow::Next);
        }

        match self.eval_expr(iter, scopes)? {
            Val::Array(id) => {
                let HeapObj::Array(v) = &self.heap[id] else {
                    return Err(EvalError::Unsupported("expected array".into()));
                };
                self.exec_for_seq(
                    Some(id),
                    0,
                    v.len(),
                    idx_name.as_deref(),
                    &bind_name,
                    body,
                    scopes,
                    ret_ty,
                )
            }
            Val::Slice {
                heap_id,
                start,
                len,
            } => self.exec_for_seq(
                heap_id,
                start,
                len,
                idx_name.as_deref(),
                &bind_name,
                body,
                scopes,
                ret_ty,
            ),
            Val::Map(id) => {
                let HeapObj::Map {
                    entries,
                    ..
                } = &self.heap[id]
                else {
                    return Err(EvalError::Unsupported("expected map".into()));
                };
                for (k, v) in entries.clone() {
                    let vars = match idx_name {
                        Some(ref kname) => vec![(kname.clone(), k), (bind_name.clone(), v)],
                        None => vec![(bind_name.clone(), k)],
                    };
                    if let Some(flow) = self.run_iter_step(vars, body, scopes, ret_ty)? {
                        return Ok(flow);
                    }
                }
                Ok(Flow::Next)
            }
            other => Err(EvalError::Unsupported(format!("unsupported for-iter: {other:?}"))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_for_seq(
        &mut self,
        heap_id: Option<usize>,
        start: usize,
        len: usize,
        idx_name: Option<&str>,
        bind_name: &str,
        body: AstId,
        scopes: &mut ScopeStack,
        ret_ty: &Type,
    ) -> Result<Flow, EvalError> {
        for i in 0..len {
            let elem = match heap_id {
                Some(id) => match &self.heap[id] {
                    HeapObj::Array(v) => {
                        v.get(start + i).cloned().ok_or(EvalError::Trap(TrapKind::TrapOob))?
                    }
                    _ => return Err(EvalError::Unsupported("expected array".into())),
                },
                None => return Err(EvalError::Trap(TrapKind::TrapOob)),
            };
            let mut vars = vec![(bind_name.to_string(), elem)];
            if let Some(iname) = idx_name {
                vars.push((iname.to_string(), Val::I64(i as i64)));
            }
            if let Some(flow) = self.run_iter_step(vars, body, scopes, ret_ty)? {
                return Ok(flow);
            }
        }
        Ok(Flow::Next)
    }

    fn exec_match(
        &mut self,
        scrutinee: AstId,
        arms: AstRange,
        scopes: &mut ScopeStack,
        ret_ty: &Type,
    ) -> Result<Flow, EvalError> {
        let scrut_val = self.eval_expr(scrutinee, scopes)?;
        let scrut_ty = self.expr_ty(scrutinee).cloned();
        for arm_id in self.arena.slice(arms).to_vec() {
            let AstNode::MatchArm {
                pattern,
                guard,
                body,
            } = *self.arena.get(arm_id)
            else {
                return Err(EvalError::Unsupported("expected MatchArm".into()));
            };
            if guard.is_some() {
                return Err(EvalError::Unsupported("match guard is outside [CORE]".into()));
            }
            if self.match_pattern(&scrut_val, scrut_ty.as_ref(), pattern)? {
                return self.exec_stmt(body, scopes, ret_ty);
            }
        }
        Ok(Flow::Next)
    }

    fn match_pattern(
        &self,
        scrut: &Val,
        scrut_ty: Option<&Type>,
        pattern: AstId,
    ) -> Result<bool, EvalError> {
        let eq_pattern_val = |lhs: &Val, rhs: &Val| match (lhs, rhs) {
            (Val::I64(a), Val::I64(b)) => a == b,
            (Val::U64(a), Val::U64(b)) => a == b,
            (Val::Bool(a), Val::Bool(b)) => a == b,
            (Val::Enum(a), Val::Enum(b)) => a == b,
            (Val::I64(a), Val::U64(b)) => (*a as u64) == *b,
            (Val::U64(a), Val::I64(b)) => *a == (*b as u64),
            _ => false,
        };
        match self.arena.get(pattern) {
            AstNode::Ident(sym) => {
                let name = self.sym(*sym);
                if name == "_" {
                    return Ok(true);
                }
                if let Some(cval) = self.globals.get(name) {
                    return Ok(eq_pattern_val(scrut, cval));
                }
                Err(EvalError::Unsupported(format!("match pattern `{name}` outside [CORE]")))
            }
            AstNode::IntLit(n) => Ok(matches!(scrut, Val::I64(s) if *s == *n)
                || matches!(scrut, Val::U64(s) if *s == (*n as u64))),
            AstNode::Unary {
                op: UnaryOp::Neg,
                operand,
            } => {
                let neg_val = match self.arena.get(*operand) {
                    AstNode::IntLit(n) => n.wrapping_neg(),
                    AstNode::Ident(sym) => match self.globals.get(self.sym(*sym)) {
                        Some(Val::I64(n)) => n.wrapping_neg(),
                        _ => {
                            return Err(EvalError::Unsupported("unsupported match pattern".into()));
                        }
                    },
                    _ => return Err(EvalError::Unsupported("unsupported match pattern".into())),
                };
                Ok(matches!(scrut, Val::I64(s) if *s == neg_val))
            }
            AstNode::EnumShorthand {
                name,
            } => {
                let Some(Type::Enum(enum_id)) = scrut_ty else {
                    return Err(EvalError::Unsupported("enum pattern needs enum scrutinee".into()));
                };
                let vname = self.sym(*name);
                let tag = self
                    .checked
                    .enum_variant_tag(*enum_id, vname)
                    .ok_or_else(|| EvalError::Unsupported(format!("unknown variant .{vname}")))?;
                Ok(matches!(scrut, Val::Enum(s) if *s == tag as i64))
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                match self.checked.field_access_kind(self.module_id, pattern) {
                    Some(FieldAccessKind::EnumVariant {
                        tag,
                    }) => return Ok(matches!(scrut, Val::Enum(s) if *s == (*tag as i64))),
                    Some(FieldAccessKind::ModuleConst {
                        name,
                        ..
                    }) => {
                        if let Some(cval) = self.globals.get(name) {
                            return Ok(eq_pattern_val(scrut, cval));
                        }
                    }
                    _ => {}
                }
                if let AstNode::Ident(enum_sym) = *self.arena.get(*object)
                    && let Some(Type::Enum(enum_id)) = scrut_ty
                {
                    let ename = self.sym(enum_sym);
                    let vname = self.sym(*field);
                    if let Some(einfo) = self.checked.get_enum(*enum_id)
                        && einfo.name == ename
                    {
                        let tag =
                            self.checked.enum_variant_tag(*enum_id, vname).ok_or_else(|| {
                                EvalError::Unsupported(format!("unknown variant {ename}.{vname}"))
                            })?;
                        return Ok(matches!(scrut, Val::Enum(s) if *s == tag as i64));
                    }
                }
                Err(EvalError::Unsupported("match pattern field access outside [CORE]".into()))
            }
            other => {
                Err(EvalError::Unsupported(format!("match pattern outside [CORE]: {other:?}")))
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
                    Val::Slice {
                        heap_id,
                        start,
                        len,
                    } => {
                        let idx = check_seq_idx(&idx_val, len)?;
                        let id = heap_id.ok_or(EvalError::Trap(TrapKind::TrapOob))?;
                        Ok(PlaceRoot::HeapIndex {
                            heap_id: id,
                            idx: start + idx,
                        })
                    }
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
                Some(Type::U64 | Type::U8) => Val::U64(raw as u64),
                Some(Type::F64) => Val::F64(raw as f64),
                Some(Type::F32) => Val::F64(((raw as f64) as f32) as f64),
                _ => Val::I64(raw),
            }),
            AstNode::FloatLit(x) => Ok(match self.expr_ty(id) {
                Some(Type::F32) => Val::F64((x as f32) as f64),
                _ => Val::F64(x),
            }),
            AstNode::StrLit(sym) => Ok(Val::Str(self.sym(sym).to_string())),
            AstNode::BoolLit(b) => Ok(Val::Bool(b)),
            AstNode::NilLit => Ok(match self.expr_ty(id) {
                Some(Type::Optional(_)) => Val::Opt(None),
                Some(Type::RefStruct(_) | Type::ArenaStruct(_)) => Val::RefStruct(None),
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
            AstNode::EnumShorthand {
                name,
            } => {
                let enum_id = unwrap_enum_type(self.expr_ty(id))
                    .ok_or_else(|| EvalError::Unsupported("missing enum type".into()))?;
                let vname = self.sym(name);
                let tag = self
                    .checked
                    .enum_variant_tag(enum_id, vname)
                    .ok_or_else(|| EvalError::Unsupported(format!("unknown .{vname}")))?;
                Ok(Val::Enum(tag as i64))
            }
            AstNode::FormatStr {
                parts,
            } => self.eval_format_str(parts, scopes),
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
            }
            | AstNode::Match {
                ..
            } => Err(EvalError::Unsupported("if/match expression outside [CORE]".into())),
            other => Err(EvalError::Unsupported(format!("expr outside [CORE]: {other:?}"))),
        }
    }

    fn eval_format_str(
        &mut self,
        parts: AstRange,
        scopes: &mut ScopeStack,
    ) -> Result<Val, EvalError> {
        let mut out = String::new();
        for part_id in self.arena.slice(parts).to_vec() {
            match self.arena.get(part_id).clone() {
                AstNode::StrLit(sym) => out.push_str(self.sym(sym)),
                AstNode::FormatPart {
                    expr,
                    spec,
                } => {
                    let v = self.eval_expr(expr, scopes)?;
                    out.push_str(&format_val(&v, &spec).map_err(EvalError::Unsupported)?);
                }
                other => return Err(EvalError::Unsupported(format!("bad format part: {other:?}"))),
            }
        }
        Ok(Val::Str(out))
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
            BinOp::Range | BinOp::RangeInclusive => {
                let lo = self.eval_expr(lhs, scopes)?;
                let hi = self.eval_expr(rhs, scopes)?;
                let mut rng = RangeStep::new(lo, hi, op == BinOp::RangeInclusive)?;
                let mut vec = Vec::new();
                while let Some(v) = rng.next() {
                    self.tick()?;
                    vec.push(v);
                }
                let len = vec.len();
                let hid = self.heap.len();
                self.heap.push(HeapObj::Array(vec));
                Ok(Val::Slice {
                    heap_id: Some(hid),
                    start: 0,
                    len,
                })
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
            Some(Type::Struct(tid) | Type::RefStruct(tid) | Type::ArenaStruct(tid)) => tid,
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
            StructKind::Ref | StructKind::Arena => {
                let hid = self.heap.len();
                self.heap.push(HeapObj::Struct {
                    type_id,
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
            Some(Type::DynArray(inner) | Type::Slice(inner)) => Some((**inner).clone()),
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
        let len = vals.len();
        let hid = self.heap.len();
        self.heap.push(HeapObj::Array(vals));
        if matches!(arr_ty, Some(Type::Slice(_))) {
            Ok(Val::Slice {
                heap_id: Some(hid),
                start: 0,
                len,
            })
        } else {
            Ok(Val::Array(hid))
        }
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
            FieldAccessKind::EnumVariant {
                tag,
            } => Ok(Val::Enum(tag as i64)),
            FieldAccessKind::ModuleConst {
                name,
                ..
            } => self
                .globals
                .get(&name)
                .cloned()
                .ok_or_else(|| EvalError::Unsupported(format!("missing const {name}"))),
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
        if let AstNode::Binary {
            op: op @ (BinOp::Range | BinOp::RangeInclusive),
            lhs,
            rhs,
        } = *self.arena.get(index)
        {
            let (base_heap, base_start, base_len) = match obj {
                Val::Array(hid) => match &self.heap[hid] {
                    HeapObj::Array(v) => (Some(hid), 0, v.len()),
                    _ => return Err(EvalError::Unsupported("expected array".into())),
                },
                Val::Slice {
                    heap_id,
                    start,
                    len,
                } => (heap_id, start, len),
                other => return Err(EvalError::Unsupported(format!("cannot slice {other:?}"))),
            };
            let lo_i = self
                .eval_expr(lhs, scopes)?
                .as_i64()
                .ok_or_else(|| EvalError::Unsupported("slice lo must be int".into()))?;
            let hi_i = self
                .eval_expr(rhs, scopes)?
                .as_i64()
                .ok_or_else(|| EvalError::Unsupported("slice hi must be int".into()))?;
            if lo_i < 0 || hi_i < 0 {
                return Err(EvalError::Trap(TrapKind::TrapOob));
            }
            let (lo, hi) = (lo_i as usize, hi_i as usize);
            let end = if op == BinOp::RangeInclusive {
                if hi >= base_len {
                    return Err(EvalError::Trap(TrapKind::TrapOob));
                }
                hi + 1
            } else {
                if hi > base_len {
                    return Err(EvalError::Trap(TrapKind::TrapOob));
                }
                hi
            };
            if lo > end {
                return Err(EvalError::Trap(TrapKind::TrapOob));
            }
            return Ok(Val::Slice {
                heap_id: base_heap,
                start: base_start + lo,
                len: end - lo,
            });
        }

        let idx_val = self.eval_expr(index, scopes)?;
        match obj {
            Val::Array(hid) => {
                let idx = self.check_arr_idx(hid, &idx_val)?;
                match &self.heap[hid] {
                    HeapObj::Array(v) => Ok(v[idx].clone()),
                    _ => unreachable!(),
                }
            }
            Val::Slice {
                heap_id,
                start,
                len,
            } => {
                let idx = check_seq_idx(&idx_val, len)?;
                let hid = heap_id.ok_or(EvalError::Trap(TrapKind::TrapOob))?;
                match &self.heap[hid] {
                    HeapObj::Array(v) => {
                        v.get(start + idx).cloned().ok_or(EvalError::Trap(TrapKind::TrapOob))
                    }
                    _ => Err(EvalError::Unsupported("expected array".into())),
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
            let recv_val = if fn_info.receiver_type.is_some() {
                let AstNode::FieldAccess {
                    object,
                    ..
                } = *self.arena.get(callee)
                else {
                    return Err(EvalError::Unsupported("expected method receiver".into()));
                };
                Some(self.eval_expr(object, scopes)?)
            } else {
                None
            };
            let mut bound: Vec<Option<AstId>> = vec![None; fn_info.params.len()];
            let mut positional = Vec::new();
            for aid in arg_ids {
                let AstNode::CallArg {
                    name,
                    value,
                } = *self.arena.get(aid)
                else {
                    return Err(EvalError::Unsupported("expected CallArg".into()));
                };
                if let Some(nsym) = name {
                    let nstr = self.sym(nsym);
                    let pos =
                        fn_info.params.iter().position(|p| p.name == nstr).ok_or_else(|| {
                            EvalError::Unsupported(format!("unknown param {nstr}"))
                        })?;
                    bound[pos] = Some(value);
                } else {
                    positional.push(value);
                }
            }
            let mut pos_iter = positional.into_iter();
            for slot in &mut bound {
                if slot.is_none() {
                    *slot = pos_iter.next();
                }
            }
            let mut evaled = Vec::with_capacity(fn_info.params.len());
            for (idx, param) in fn_info.params.iter().enumerate() {
                let eid = bound[idx]
                    .ok_or_else(|| EvalError::Unsupported(format!("missing arg {}", param.name)))?;
                let raw = self.eval_expr(eid, scopes)?;
                evaled.push(self.coerce_expr(raw, eid, &param.ty)?);
            }
            return self.call_fn(fn_id, recv_val, evaled);
        }

        match self.arena.get(callee).clone() {
            AstNode::Ident(sym) => match self.sym(sym) {
                "len" => {
                    let v = self.eval_expr(single_call_arg(self.arena, &arg_ids)?, scopes)?;
                    self.collection_len(&v).map(Val::I64)
                }
                "arena_alloc" => {
                    self.eval_arena_alloc(single_call_arg(self.arena, &arg_ids)?, scopes)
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
                    (
                        v @ (Val::Str(_)
                        | Val::Array(_)
                        | Val::Slice {
                            ..
                        }
                        | Val::Map(_)),
                        "len",
                    ) if arg_ids.is_empty() => self.collection_len(&v).map(Val::I64),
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

    fn eval_arena_alloc(
        &mut self,
        arg_expr: AstId,
        scopes: &mut ScopeStack,
    ) -> Result<Val, EvalError> {
        if let AstNode::Ident(sym) = *self.arena.get(arg_expr) {
            let name = self.sym(sym);
            let is_val =
                scopes.iter().any(|s| s.contains_key(name)) || self.globals.contains_key(name);
            if !is_val {
                if let Some(Type::ArenaStruct(tid) | Type::Struct(tid)) =
                    self.checked.module_types.get(&(self.module_id, name.to_string())).cloned()
                {
                    let info = self
                        .checked
                        .get_struct(tid)
                        .ok_or_else(|| EvalError::Unsupported("missing struct".into()))?
                        .clone();
                    let mut fields = Vec::with_capacity(info.fields.len());
                    for f in &info.fields {
                        fields.push(
                            default_val(&f.ty, self.checked, &mut self.heap)
                                .map_err(EvalError::Unsupported)?,
                        );
                    }
                    let hid = self.heap.len();
                    self.heap.push(HeapObj::Struct {
                        type_id: tid,
                        fields,
                    });
                    return Ok(Val::RefStruct(Some(hid)));
                }
            }
        }
        match self.eval_expr(arg_expr, scopes)? {
            Val::Struct {
                type_id,
                fields,
            } => {
                let hid = self.heap.len();
                self.heap.push(HeapObj::Struct {
                    type_id,
                    fields,
                });
                Ok(Val::RefStruct(Some(hid)))
            }
            Val::RefStruct(Some(old_id)) => {
                let cloned = match &self.heap[old_id] {
                    HeapObj::Struct {
                        type_id,
                        fields,
                    } => HeapObj::Struct {
                        type_id: *type_id,
                        fields: fields.clone(),
                    },
                    _ => return Err(EvalError::Unsupported("expected struct on heap".into())),
                };
                let hid = self.heap.len();
                self.heap.push(cloned);
                Ok(Val::RefStruct(Some(hid)))
            }
            Val::RefStruct(None) => Err(EvalError::Trap(TrapKind::TrapNull)),
            other => Err(EvalError::Unsupported(format!("arena_alloc on {other:?}"))),
        }
    }

    fn collection_len(&self, val: &Val) -> Result<i64, EvalError> {
        match val {
            Val::Str(s) => Ok(s.len() as i64),
            Val::Slice {
                len,
                ..
            } => Ok(*len as i64),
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
            Type::Struct(id) | Type::RefStruct(id) | Type::ArenaStruct(id) => *id,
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
                    "u8" => Some(Type::U8),
                    "i32" => Some(Type::I32),
                    "i64" => Some(Type::I64),
                    "u64" | "u32" => Some(Type::U64),
                    "f32" => Some(Type::F32),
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
            AstNode::TypeSlice {
                elem,
            } => Some(Type::Slice(Box::new(self.resolve_ast_type(*elem)?))),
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

struct RangeStep {
    cur: i128,
    end: i128,
    inclusive: bool,
    unsigned: bool,
}

impl RangeStep {
    fn new(lo: Val, hi: Val, inclusive: bool) -> Result<Self, EvalError> {
        match (lo, hi) {
            (Val::I64(a), Val::I64(b)) => Ok(Self {
                cur: a as i128,
                end: b as i128,
                inclusive,
                unsigned: false,
            }),
            (Val::U64(a), Val::U64(b)) => Ok(Self {
                cur: a as i128,
                end: b as i128,
                inclusive,
                unsigned: true,
            }),
            _ => Err(EvalError::Unsupported("range bounds must match int type".into())),
        }
    }

    fn next(&mut self) -> Option<Val> {
        let keep = if self.inclusive {
            self.cur <= self.end
        } else {
            self.cur < self.end
        };
        if !keep {
            return None;
        }
        let v = if self.unsigned {
            Val::U64(self.cur as u64)
        } else {
            Val::I64(self.cur as i64)
        };
        self.cur += 1;
        Some(v)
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
            (Val::U64(a), Val::U64(b)) => Ok(Val::U64(match op {
                BinOp::Add => a.wrapping_add(b),
                BinOp::Sub => a.wrapping_sub(b),
                BinOp::Mul => a.wrapping_mul(b),
                BinOp::Div if b == 0 => return Err(EvalError::Trap(TrapKind::TrapOob)),
                BinOp::Div => a / b,
                BinOp::Rem if b == 0 => return Err(EvalError::Trap(TrapKind::TrapOob)),
                BinOp::Rem => a % b,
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
                r.as_u64().ok_or_else(|| EvalError::Unsupported("shift rhs must be int".into()))?;
            let sh = (s & 63) as u32;
            match l {
                Val::I64(a) => Ok(Val::I64(match op {
                    BinOp::BitAnd => a & (s as i64),
                    BinOp::BitOr => a | (s as i64),
                    BinOp::BitXor => a ^ (s as i64),
                    BinOp::Shl => a.wrapping_shl(sh),
                    BinOp::Shr => a.wrapping_shr(sh),
                    _ => unreachable!(),
                })),
                Val::U64(a) => Ok(Val::U64(match op {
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
            (Val::U64(a), Val::U64(b)) => Ok(Val::Bool(cmp_ord(op, &a, &b))),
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

fn unwrap_enum_type(ty: Option<&Type>) -> Option<TypeDefId> {
    match ty? {
        Type::Enum(id) => Some(*id),
        Type::Optional(inner) => unwrap_enum_type(Some(inner)),
        _ => None,
    }
}

fn apply_unary(op: UnaryOp, v: Val) -> Result<Val, EvalError> {
    match (op, v) {
        (UnaryOp::Neg, Val::I64(n)) => Ok(Val::I64(n.wrapping_neg())),
        (UnaryOp::Neg, Val::U64(n)) => Ok(Val::U64(0u64.wrapping_sub(n))),
        (UnaryOp::Neg, Val::F64(x)) => Ok(Val::F64(-x)),
        (UnaryOp::Not, Val::Bool(b)) => Ok(Val::Bool(!b)),
        (UnaryOp::BitNot, Val::I64(n)) => Ok(Val::I64(!n)),
        (UnaryOp::BitNot, Val::U64(n)) => Ok(Val::U64(!n)),
        (op, val) => Err(EvalError::Unsupported(format!("bad unary {op:?} on {val:?}"))),
    }
}

fn cast_val(val: Val, target: &Type) -> Result<Val, EvalError> {
    match target {
        Type::I64 => Ok(Val::I64(to_i64(&val)?)),
        Type::U64 => Ok(Val::U64(to_u64(&val)?)),
        Type::I32 => Ok(Val::I64((to_i64(&val)? as i32) as i64)),
        Type::U8 => Ok(Val::U64(u64::from(to_u64(&val)? as u8))),
        Type::F64 => Ok(Val::F64(to_f64(&val)?)),
        Type::F32 => Ok(Val::F64(match val {
            Val::F64(x) => (x as f32) as f64,
            Val::I64(n) => (n as f32) as f64,
            Val::U64(u) => (u as f32) as f64,
            Val::Bool(b) => {
                if b {
                    1.0
                } else {
                    0.0
                }
            }
            other => return Err(EvalError::Unsupported(format!("cast {other:?} as f32"))),
        })),
        Type::Bool => Ok(Val::Bool(match val {
            Val::Bool(b) => b,
            Val::I64(n) => n != 0,
            Val::U64(u) => u != 0,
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
        Val::U64(u) => Ok(*u as f64),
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
        Val::U64(u) => Ok(*u as i64),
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
        Val::Enum(tag) => Ok(*tag),
        other => Err(EvalError::Unsupported(format!("cast {other:?} as int"))),
    }
}

fn to_u64(val: &Val) -> Result<u64, EvalError> {
    match val {
        Val::U64(u) => Ok(*u),
        Val::I64(n) => Ok(*n as u64),
        Val::F64(x) => Ok(if x.is_nan() || *x <= 0.0 {
            0
        } else if *x >= 18446744073709551616.0 {
            u64::MAX
        } else {
            *x as u64
        }),
        Val::Bool(b) => Ok(u64::from(*b)),
        Val::Enum(tag) => Ok(*tag as u64),
        other => Err(EvalError::Unsupported(format!("cast {other:?} as uint"))),
    }
}
