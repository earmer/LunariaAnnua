//! Static type checker, Arena POD isolation verifier, and transitive call-graph capability guards.

use std::collections::{HashMap, HashSet};

use lunaria_syntax::{AstId, AstNode, AstRange, BinOp, CapabilityKind, Span, UnaryOp};

use crate::diagnostic::CompilerDiagnostics;
use crate::resolver::{LoadedModule, ModuleGraph};
use crate::types::{ModuleId, StructKind, Type, TypeDefId};

/// Unique identifier for a function or method across the entire [`ModuleGraph`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct FnId(pub usize);

/// Field metadata for a struct declaration.
#[derive(Clone, Debug)]
pub struct FieldInfo {
    pub name: String,
    pub is_pub: bool,
    pub ty: Type,
    pub span: Span,
}

/// Struct declaration metadata.
#[derive(Clone, Debug)]
pub struct StructInfo {
    pub id: TypeDefId,
    pub name: String,
    pub kind: StructKind,
    pub is_pub: bool,
    pub fields: Vec<FieldInfo>,
    pub span: Span,
}

/// Enum variant metadata.
#[derive(Clone, Debug)]
pub struct VariantInfo {
    pub name: String,
    pub tag: u32,
    pub payload: Vec<Type>,
}

/// Enum declaration metadata.
#[derive(Clone, Debug)]
pub struct EnumInfo {
    pub id: TypeDefId,
    pub name: String,
    pub is_pub: bool,
    pub variants: Vec<VariantInfo>,
    pub span: Span,
}

/// Interface declaration metadata.
#[derive(Clone, Debug)]
pub struct InterfaceInfo {
    pub id: TypeDefId,
    pub name: String,
    pub is_pub: bool,
    pub methods: Vec<String>,
}

/// Function parameter metadata.
#[derive(Clone, Debug)]
pub struct ParamInfo {
    pub name: String,
    pub ty: Type,
}

/// Function or receiver method metadata.
#[derive(Clone, Debug)]
pub struct FnInfo {
    pub id: FnId,
    pub module: ModuleId,
    pub ast_id: AstId,
    pub name: String,
    pub receiver_type: Option<Type>,
    pub is_pub: bool,
    pub caps: Vec<CapabilityKind>,
    pub params: Vec<ParamInfo>,
    pub ret: Type,
    pub span: Span,
    /// Direct heap/ARC allocation detected in this function's body.
    pub direct_alloc: bool,
    /// Direct forbidden host/IO call detected in this function's body.
    pub direct_host_io: bool,
    /// Direct callees invoked by this function.
    pub callees: Vec<FnId>,
}

impl FnInfo {
    /// Returns `true` if this function carries the given capability annotation.
    pub fn has_cap(&self, cap: CapabilityKind) -> bool {
        self.caps.contains(&cap)
    }
}

/// Type-checked program metadata produced by [`check_program`].
#[derive(Debug)]
pub struct CheckedProgram {
    pub structs: Vec<StructInfo>,
    pub enums: Vec<EnumInfo>,
    pub interfaces: Vec<InterfaceInfo>,
    pub functions: Vec<FnInfo>,
    pub struct_map: HashMap<TypeDefId, usize>,
    pub enum_map: HashMap<TypeDefId, usize>,
    pub expr_types: HashMap<(ModuleId, AstId), Type>,
    pub call_targets: HashMap<(ModuleId, AstId), FnId>,
    /// Per-module top-level type symbols: `(ModuleId, name) -> Type`.
    pub module_types: HashMap<(ModuleId, String), Type>,
    /// Per-module top-level function symbols: `(ModuleId, name) -> FnId`.
    pub module_fns: HashMap<(ModuleId, String), FnId>,
    /// Receiver methods: `(Type, method_name) -> FnId`.
    pub methods: HashMap<(Type, String), FnId>,
}

impl CheckedProgram {
    /// Looks up a struct definition by `TypeDefId`.
    pub fn get_struct(&self, id: TypeDefId) -> Option<&StructInfo> {
        self.struct_map.get(&id).map(|&i| &self.structs[i])
    }

    /// Looks up an enum definition by `TypeDefId`.
    pub fn get_enum(&self, id: TypeDefId) -> Option<&EnumInfo> {
        self.enum_map.get(&id).map(|&i| &self.enums[i])
    }

    /// Returns the inferred type of an AST node if recorded.
    pub fn expr_type(&self, module: ModuleId, id: AstId) -> Option<&Type> {
        self.expr_types.get(&(module, id))
    }

    /// Finds the `main` function in the entry module, if present.
    pub fn find_entry_main(&self, entry: ModuleId) -> Option<FnId> {
        self.module_fns.get(&(entry, "main".to_string())).copied()
    }
}

/// Runs full static type checking, Arena POD isolation verification, and
/// transitive call-graph capability checking over `graph`.
pub fn check_program(graph: &ModuleGraph, diags: &mut CompilerDiagnostics) -> CheckedProgram {
    let mut checker = TypeChecker::new(graph, diags);
    checker.collect_type_names();
    checker.collect_declarations();
    checker.check_arena_pod_isolation();
    checker.check_all_bodies();
    checker.check_capability_guards();
    checker.program
}

struct TypeChecker<'a> {
    graph: &'a ModuleGraph,
    diags: &'a mut CompilerDiagnostics,
    program: CheckedProgram,
    /// Per-function scopes during body checking.
    scopes: Vec<HashMap<String, Type>>,
    current_module: ModuleId,
    current_fn: Option<FnId>,
    current_ret: Type,
}

impl<'a> TypeChecker<'a> {
    fn new(graph: &'a ModuleGraph, diags: &'a mut CompilerDiagnostics) -> Self {
        Self {
            graph,
            diags,
            program: CheckedProgram {
                structs: Vec::new(),
                enums: Vec::new(),
                interfaces: Vec::new(),
                functions: Vec::new(),
                struct_map: HashMap::new(),
                enum_map: HashMap::new(),
                expr_types: HashMap::new(),
                call_targets: HashMap::new(),
                module_types: HashMap::new(),
                module_fns: HashMap::new(),
                methods: HashMap::new(),
            },
            scopes: Vec::new(),
            current_module: graph.entry,
            current_fn: None,
            current_ret: Type::Unit,
        }
    }

    fn module(&self, id: ModuleId) -> &'a LoadedModule {
        self.graph.get(id)
    }

    fn err(&mut self, module: ModuleId, code: &str, msg: impl Into<String>, span: Span) {
        let m = self.module(module);
        self.diags.error(&m.path, m.source.as_bytes(), code, msg, span);
    }

    /// Pass 1: Register all nominal type names so forward references and cross-module types resolve.
    fn collect_type_names(&mut self) {
        for &mod_id in &self.graph.topo_order {
            let m = self.module(mod_id);
            let AstNode::Module {
                items,
            } = *m.arena.get(m.root)
            else {
                continue;
            };
            let mut type_idx = 0usize;
            for &item_id in m.arena.slice(items) {
                match *m.arena.get(item_id) {
                    AstNode::StructDecl {
                        is_ref,
                        name,
                        caps,
                        ..
                    } => {
                        let name_str = m.interner.resolve(name).to_string();
                        let is_arena = has_arena_cap(m, caps);
                        let id = TypeDefId {
                            module: mod_id,
                            index: type_idx,
                        };
                        type_idx += 1;
                        let ty = if is_arena {
                            Type::ArenaStruct(id)
                        } else if is_ref {
                            Type::RefStruct(id)
                        } else {
                            Type::Struct(id)
                        };
                        self.program.module_types.insert((mod_id, name_str), ty);
                    }
                    AstNode::EnumDecl {
                        name,
                        ..
                    } => {
                        let name_str = m.interner.resolve(name).to_string();
                        let id = TypeDefId {
                            module: mod_id,
                            index: type_idx,
                        };
                        type_idx += 1;
                        self.program.module_types.insert((mod_id, name_str), Type::Enum(id));
                    }
                    AstNode::InterfaceDecl {
                        name,
                        ..
                    } => {
                        let name_str = m.interner.resolve(name).to_string();
                        let id = TypeDefId {
                            module: mod_id,
                            index: type_idx,
                        };
                        type_idx += 1;
                        self.program.module_types.insert((mod_id, name_str), Type::Interface(id));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Pass 2: Resolve field types, enum variants, interfaces, and function signatures.
    fn collect_declarations(&mut self) {
        for &mod_id in &self.graph.topo_order {
            let m = self.module(mod_id);
            let AstNode::Module {
                items,
            } = *m.arena.get(m.root)
            else {
                continue;
            };
            let item_ids: Vec<AstId> = m.arena.slice(items).to_vec();
            for item_id in item_ids {
                let node = m.arena.get(item_id).clone();
                let span = m.arena.span(item_id);
                match node {
                    AstNode::StructDecl {
                        is_pub,
                        is_ref,
                        name,
                        caps,
                        fields,
                    } => {
                        let name_str = m.interner.resolve(name).to_string();
                        let Some(ty) =
                            self.program.module_types.get(&(mod_id, name_str.clone())).cloned()
                        else {
                            continue;
                        };
                        let (id, kind) = match ty {
                            Type::Struct(id) => (id, StructKind::Value),
                            Type::RefStruct(id) => (id, StructKind::Ref),
                            Type::ArenaStruct(id) => (id, StructKind::Arena),
                            _ => continue,
                        };
                        if is_ref && has_arena_cap(m, caps) {
                            self.err(
                                mod_id,
                                "E3100",
                                format!("struct `{name_str}` cannot be both `ref` and `@arena`"),
                                span,
                            );
                        }
                        let mut field_infos = Vec::new();
                        for &fid in m.arena.slice(fields) {
                            if let AstNode::FieldDecl {
                                is_pub: f_pub,
                                name: fname,
                                ty: fty_id,
                                ..
                            } = *m.arena.get(fid)
                            {
                                let fty = self.resolve_type(mod_id, fty_id);
                                field_infos.push(FieldInfo {
                                    name: m.interner.resolve(fname).to_string(),
                                    is_pub: f_pub,
                                    ty: fty,
                                    span: m.arena.span(fid),
                                });
                            }
                        }
                        let idx = self.program.structs.len();
                        self.program.structs.push(StructInfo {
                            id,
                            name: name_str,
                            kind,
                            is_pub,
                            fields: field_infos,
                            span,
                        });
                        self.program.struct_map.insert(id, idx);
                    }
                    AstNode::EnumDecl {
                        is_pub,
                        name,
                        variants,
                    } => {
                        let name_str = m.interner.resolve(name).to_string();
                        let Some(Type::Enum(id)) =
                            self.program.module_types.get(&(mod_id, name_str.clone())).cloned()
                        else {
                            continue;
                        };
                        let mut var_infos = Vec::new();
                        for (tag, &vid) in m.arena.slice(variants).iter().enumerate() {
                            if let AstNode::EnumVariant {
                                name: vname,
                                payload,
                            } = *m.arena.get(vid)
                            {
                                let mut payload_tys = Vec::new();
                                for &pty_id in m.arena.slice(payload) {
                                    payload_tys.push(self.resolve_type(mod_id, pty_id));
                                }
                                var_infos.push(VariantInfo {
                                    name: m.interner.resolve(vname).to_string(),
                                    tag: tag as u32,
                                    payload: payload_tys,
                                });
                            }
                        }
                        let idx = self.program.enums.len();
                        self.program.enums.push(EnumInfo {
                            id,
                            name: name_str,
                            is_pub,
                            variants: var_infos,
                            span,
                        });
                        self.program.enum_map.insert(id, idx);
                    }
                    AstNode::InterfaceDecl {
                        is_pub,
                        name,
                        methods,
                    } => {
                        let name_str = m.interner.resolve(name).to_string();
                        let Some(Type::Interface(id)) =
                            self.program.module_types.get(&(mod_id, name_str.clone())).cloned()
                        else {
                            continue;
                        };
                        let mut mnames = Vec::new();
                        for &mid in m.arena.slice(methods) {
                            if let AstNode::InterfaceMethod {
                                name: mname,
                                ..
                            } = *m.arena.get(mid)
                            {
                                mnames.push(m.interner.resolve(mname).to_string());
                            }
                        }
                        self.program.interfaces.push(InterfaceInfo {
                            id,
                            name: name_str,
                            is_pub,
                            methods: mnames,
                        });
                    }
                    AstNode::FnDecl {
                        is_pub,
                        receiver,
                        name,
                        caps,
                        params,
                        ret_type,
                        ..
                    } => {
                        let fn_name = m.interner.resolve(name).to_string();
                        let mut cap_list = Vec::new();
                        for &cid in m.arena.slice(caps) {
                            if let AstNode::Capability {
                                kind,
                            } = *m.arena.get(cid)
                            {
                                cap_list.push(kind);
                            }
                        }
                        let recv_ty = receiver.and_then(|rid| {
                            if let AstNode::Param {
                                ty: Some(ty_id),
                                ..
                            } = *m.arena.get(rid)
                            {
                                Some(self.resolve_type(mod_id, ty_id))
                            } else {
                                None
                            }
                        });
                        let mut param_infos = Vec::new();
                        for &pid in m.arena.slice(params) {
                            if let AstNode::Param {
                                name: pname,
                                ty,
                                ..
                            } = *m.arena.get(pid)
                            {
                                let pty =
                                    ty.map_or(Type::Unknown, |tid| self.resolve_type(mod_id, tid));
                                param_infos.push(ParamInfo {
                                    name: m.interner.resolve(pname).to_string(),
                                    ty: pty,
                                });
                            }
                        }
                        let ret = ret_type.map_or(Type::Unit, |tid| self.resolve_type(mod_id, tid));
                        let fn_id = FnId(self.program.functions.len());
                        let is_host_io = m.is_builtin && (m.name == "std.fs" || m.name == "std.io");
                        self.program.functions.push(FnInfo {
                            id: fn_id,
                            module: mod_id,
                            ast_id: item_id,
                            name: fn_name.clone(),
                            receiver_type: recv_ty.clone(),
                            is_pub,
                            caps: cap_list,
                            params: param_infos,
                            ret,
                            span,
                            direct_alloc: false,
                            direct_host_io: is_host_io,
                            callees: Vec::new(),
                        });
                        if let Some(rty) = recv_ty {
                            self.program.methods.insert((rty, fn_name), fn_id);
                        } else {
                            self.program.module_fns.insert((mod_id, fn_name), fn_id);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Pass 3: Enforce Arena POD isolation rules on struct definitions.
    fn check_arena_pod_isolation(&mut self) {
        let structs_snapshot: Vec<StructInfo> = self.program.structs.clone();
        for s in &structs_snapshot {
            match s.kind {
                StructKind::Arena => {
                    for f in &s.fields {
                        if f.ty.is_arc_managed() {
                            self.err(
                                s.id.module,
                                "E3101",
                                format!(
                                    "arena struct `{}` field `{}` has ARC-managed type `{}`; arena structs must be POD",
                                    s.name, f.name, f.ty
                                ),
                                f.span,
                            );
                        }
                    }
                }
                StructKind::Ref => {
                    for f in &s.fields {
                        if f.ty.is_arena_type() {
                            self.err(
                                s.id.module,
                                "E3102",
                                format!(
                                    "ref struct `{}` field `{}` holds arena type `{}`; arena values must not escape into persistent ref structs",
                                    s.name, f.name, f.ty
                                ),
                                f.span,
                            );
                        }
                    }
                }
                StructKind::Value => {}
            }
        }
    }

    /// Pass 4: Type-check all function bodies and collect direct allocations and call-graph edges.
    fn check_all_bodies(&mut self) {
        let fn_count = self.program.functions.len();
        for idx in 0..fn_count {
            let fn_id = FnId(idx);
            let mod_id = self.program.functions[idx].module;
            let ast_id = self.program.functions[idx].ast_id;
            let ret_ty = self.program.functions[idx].ret.clone();

            self.current_module = mod_id;
            self.current_fn = Some(fn_id);
            self.current_ret = ret_ty;
            self.scopes.clear();
            self.push_scope();

            let m = self.module(mod_id);
            let AstNode::FnDecl {
                receiver,
                params,
                body,
                ..
            } = *m.arena.get(ast_id)
            else {
                continue;
            };

            if let Some(rid) = receiver
                && let AstNode::Param {
                    name,
                    ..
                } = *m.arena.get(rid)
                && let Some(rty) = self.program.functions[idx].receiver_type.clone()
            {
                let rname = m.interner.resolve(name).to_string();
                self.define_var(rname, rty);
            }

            let param_infos = self.program.functions[idx].params.clone();
            for p in param_infos {
                self.define_var(p.name, p.ty);
            }
            let _ = params;

            self.check_stmt(body);
            self.pop_scope();
        }
        self.current_fn = None;
    }

    /// Pass 5: Transitive call-graph capability guard enforcement.
    fn check_capability_guards(&mut self) {
        let n = self.program.functions.len();
        for idx in 0..n {
            let fn_id = FnId(idx);
            let caps = self.program.functions[idx].caps.clone();
            if caps.is_empty() {
                continue;
            }
            let reachable = self.reachable_functions(fn_id);
            let mod_id = self.program.functions[idx].module;
            let fn_name = self.program.functions[idx].name.clone();
            let span = self.program.functions[idx].span;

            if caps.contains(&CapabilityKind::NoAlloc) {
                for target in &reachable {
                    let tf = &self.program.functions[target.0];
                    if tf.direct_alloc {
                        self.err(
                            mod_id,
                            "E3201",
                            format!(
                                "`@no_alloc` function `{fn_name}` performs or transitively calls heap/ARC allocation in `{}`",
                                tf.name
                            ),
                            span,
                        );
                        break;
                    }
                }
            }

            if caps.contains(&CapabilityKind::ReadonlyAppend) {
                for target in &reachable {
                    if *target == fn_id {
                        continue;
                    }
                    let tf = &self.program.functions[target.0];
                    if tf.has_cap(CapabilityKind::Transactional) {
                        self.err(
                            mod_id,
                            "E3202",
                            format!(
                                "`@readonly_append` function `{fn_name}` cannot call `@transactional` function `{}`",
                                tf.name
                            ),
                            span,
                        );
                        break;
                    }
                }
            }

            if caps.contains(&CapabilityKind::Sandbox) {
                for target in &reachable {
                    let tf = &self.program.functions[target.0];
                    if tf.direct_host_io {
                        self.err(
                            mod_id,
                            "E3203",
                            format!(
                                "`@sandbox` function `{fn_name}` cannot call forbidden host/IO function `{}`",
                                tf.name
                            ),
                            span,
                        );
                        break;
                    }
                }
            }
        }
    }

    fn reachable_functions(&self, start: FnId) -> Vec<FnId> {
        let mut visited = HashSet::new();
        let mut stack = vec![start];
        let mut out = Vec::new();
        while let Some(curr) = stack.pop() {
            if visited.insert(curr) {
                out.push(curr);
                for &callee in &self.program.functions[curr.0].callees {
                    if !visited.contains(&callee) {
                        stack.push(callee);
                    }
                }
            }
        }
        out
    }

    fn mark_current_alloc(&mut self) {
        if let Some(fid) = self.current_fn {
            self.program.functions[fid.0].direct_alloc = true;
        }
    }

    fn mark_current_host_io(&mut self) {
        if let Some(fid) = self.current_fn {
            self.program.functions[fid.0].direct_host_io = true;
        }
    }

    fn record_call_edge(&mut self, callee: FnId) {
        if let Some(fid) = self.current_fn {
            let list = &mut self.program.functions[fid.0].callees;
            if !list.contains(&callee) {
                list.push(callee);
            }
        }
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    fn define_var(&mut self, name: String, ty: Type) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name, ty);
        }
    }

    fn lookup_var(&self, name: &str) -> Option<Type> {
        for scope in self.scopes.iter().rev() {
            if let Some(ty) = scope.get(name) {
                return Some(ty.clone());
            }
        }
        None
    }

    fn resolve_type(&mut self, mod_id: ModuleId, ty_id: AstId) -> Type {
        let m = self.module(mod_id);
        let node = m.arena.get(ty_id).clone();
        match node {
            AstNode::TypeNamed {
                path,
            } => {
                let segs: Vec<String> = m
                    .arena
                    .slice(path)
                    .iter()
                    .filter_map(|&sid| match *m.arena.get(sid) {
                        AstNode::Ident(sym) => Some(m.interner.resolve(sym).to_string()),
                        _ => None,
                    })
                    .collect();
                self.resolve_named_type(mod_id, &segs, m.arena.span(ty_id))
            }
            AstNode::TypeSlice {
                elem,
            } => Type::Slice(Box::new(self.resolve_type(mod_id, elem))),
            AstNode::TypeDynArray {
                elem,
            } => Type::DynArray(Box::new(self.resolve_type(mod_id, elem))),
            AstNode::TypeMap {
                key,
                value,
            } => Type::Map(
                Box::new(self.resolve_type(mod_id, key)),
                Box::new(self.resolve_type(mod_id, value)),
            ),
            AstNode::TypeOptional {
                inner,
            } => Type::Optional(Box::new(self.resolve_type(mod_id, inner))),
            AstNode::TypeResult {
                inner,
            } => Type::Result(Box::new(self.resolve_type(mod_id, inner))),
            AstNode::TypeWeak {
                inner,
            } => Type::Weak(Box::new(self.resolve_type(mod_id, inner))),
            AstNode::TypeFn {
                params,
                ret,
            } => {
                let ptys = m
                    .arena
                    .slice(params)
                    .iter()
                    .map(|&pid| self.resolve_type(mod_id, pid))
                    .collect();
                let rty = ret.map_or(Type::Unit, |rid| self.resolve_type(mod_id, rid));
                Type::Fn {
                    params: ptys,
                    ret: Box::new(rty),
                }
            }
            _ => Type::Unknown,
        }
    }

    fn resolve_named_type(&mut self, mod_id: ModuleId, segs: &[String], span: Span) -> Type {
        if segs.len() == 1 {
            match segs[0].as_str() {
                "bool" => return Type::Bool,
                "u8" => return Type::U8,
                "u32" => return Type::U64,
                "i32" => return Type::I32,
                "i64" => return Type::I64,
                "u64" => return Type::U64,
                "f32" => return Type::F32,
                "f64" => return Type::F64,
                "str" => return Type::Str,
                "RID" => return Type::Rid,
                "unit" | "void" => return Type::Unit,
                other => {
                    if let Some(ty) = self.program.module_types.get(&(mod_id, other.to_string())) {
                        return ty.clone();
                    }
                    self.err(mod_id, "E3001", format!("unknown type `{other}`"), span);
                    return Type::Error;
                }
            }
        }
        if segs.len() == 2 {
            let m = self.module(mod_id);
            if let Some(&target_mod) = m.imports.get(&segs[0])
                && let Some(ty) = self.program.module_types.get(&(target_mod, segs[1].clone()))
            {
                return ty.clone();
            }
            return Type::BuiltinNamed(segs.join("."));
        }
        Type::BuiltinNamed(segs.join("."))
    }

    fn check_stmt(&mut self, stmt_id: AstId) {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let node = m.arena.get(stmt_id).clone();
        let span = m.arena.span(stmt_id);

        match node {
            AstNode::Block {
                stmts,
            } => {
                self.push_scope();
                let list: Vec<AstId> = m.arena.slice(stmts).to_vec();
                for sid in list {
                    self.check_stmt(sid);
                }
                self.pop_scope();
            }
            AstNode::VarDecl {
                name,
                ty,
                init,
                ..
            } => {
                let var_name = m.interner.resolve(name).to_string();
                let ann_ty = ty.map(|tid| self.resolve_type(mod_id, tid));
                let init_ty = init.map(|iid| self.check_expr(iid, ann_ty.as_ref()));
                let final_ty = match (ann_ty, init_ty) {
                    (Some(a), Some(i)) => {
                        if !types_compatible(&a, &i) {
                            self.err(
                                mod_id,
                                "E3002",
                                format!(
                                    "type mismatch for `{var_name}`: expected `{a}`, found `{i}`"
                                ),
                                span,
                            );
                        }
                        a
                    }
                    (Some(a), None) => a,
                    (None, Some(i)) => i,
                    (None, None) => Type::Unknown,
                };
                self.program.expr_types.insert((mod_id, stmt_id), final_ty.clone());
                self.define_var(var_name, final_ty);
            }
            AstNode::Assign {
                target,
                value,
                ..
            } => {
                let tty = self.check_expr(target, None);
                let _vty = self.check_expr(value, Some(&tty));
            }
            AstNode::Return {
                value,
            } => {
                let expected = self.current_ret.clone();
                if let Some(vid) = value {
                    let vty = self.check_expr(vid, Some(&expected));
                    if !types_compatible(&expected, &vty) {
                        self.err(
                            mod_id,
                            "E3003",
                            format!("return type mismatch: expected `{expected}`, found `{vty}`"),
                            span,
                        );
                    }
                }
            }
            AstNode::While {
                cond,
                body,
            } => {
                let _ = self.check_expr(cond, Some(&Type::Bool));
                self.check_stmt(body);
            }
            AstNode::For {
                index,
                binding,
                iter,
                body,
            } => {
                let iter_ty = self.check_expr(iter, None);
                let elem_ty = match iter_ty {
                    Type::Slice(e) | Type::DynArray(e) => *e,
                    _ => Type::I64,
                };
                self.push_scope();
                if let Some(idx_sym) = index {
                    self.define_var(m.interner.resolve(idx_sym).to_string(), Type::I64);
                }
                self.define_var(m.interner.resolve(binding).to_string(), elem_ty);
                self.check_stmt(body);
                self.pop_scope();
            }
            AstNode::ExprStmt {
                expr,
            } => {
                let _ = self.check_expr(expr, None);
            }
            AstNode::Break {
                value,
            } => {
                if let Some(v) = value {
                    let _ = self.check_expr(v, None);
                }
            }
            AstNode::Continue | AstNode::Error => {}
            _ => {
                let _ = self.check_expr(stmt_id, None);
            }
        }
    }

    fn check_expr(&mut self, expr_id: AstId, expected: Option<&Type>) -> Type {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let node = m.arena.get(expr_id).clone();
        let span = m.arena.span(expr_id);

        let ty = match node {
            AstNode::IntLit(_) => {
                if let Some(exp) = expected
                    && exp.is_int()
                {
                    exp.clone()
                } else {
                    Type::I64
                }
            }
            AstNode::FloatLit(_) => {
                if let Some(exp) = expected
                    && exp.is_float()
                {
                    exp.clone()
                } else {
                    Type::F64
                }
            }
            AstNode::StrLit(_) => Type::Str,
            AstNode::BoolLit(_) => Type::Bool,
            AstNode::NilLit => expected.cloned().unwrap_or(Type::Unknown),
            AstNode::Ident(sym) => {
                let name = m.interner.resolve(sym).to_string();
                if let Some(vty) = self.lookup_var(&name) {
                    vty
                } else if let Some(&target_mod) = m.imports.get(&name) {
                    Type::Module(target_mod)
                } else if let Some(&fid) = self.program.module_fns.get(&(mod_id, name.clone())) {
                    let f = &self.program.functions[fid.0];
                    Type::Fn {
                        params: f.params.iter().map(|p| p.ty.clone()).collect(),
                        ret: Box::new(f.ret.clone()),
                    }
                } else if let Some(ty) = self.program.module_types.get(&(mod_id, name.clone())) {
                    ty.clone()
                } else {
                    Type::Unknown
                }
            }
            AstNode::EnumShorthand {
                ..
            } => expected.cloned().unwrap_or(Type::Unknown),
            AstNode::Unary {
                op,
                operand,
            } => {
                let oty = self.check_expr(operand, expected);
                match op {
                    UnaryOp::Not => Type::Bool,
                    UnaryOp::Neg | UnaryOp::BitNot => oty,
                }
            }
            AstNode::Binary {
                op,
                lhs,
                rhs,
            } => {
                let lty = self.check_expr(lhs, None);
                let rty = self.check_expr(rhs, Some(&lty));
                match op {
                    BinOp::Eq
                    | BinOp::Ne
                    | BinOp::Lt
                    | BinOp::Le
                    | BinOp::Gt
                    | BinOp::Ge
                    | BinOp::And
                    | BinOp::Or => Type::Bool,
                    BinOp::Range | BinOp::RangeInclusive => Type::Slice(Box::new(Type::I64)),
                    BinOp::Coalesce => match lty {
                        Type::Optional(inner) => *inner,
                        _ => rty,
                    },
                    _ => {
                        if lty.is_float() || rty.is_float() {
                            if lty == Type::F32 || rty == Type::F32 {
                                Type::F32
                            } else {
                                Type::F64
                            }
                        } else {
                            lty
                        }
                    }
                }
            }
            AstNode::StructLit {
                ty,
                fields,
            } => {
                let sty = ty.map_or(Type::Unknown, |tid| self.check_expr(tid, None));
                if matches!(sty, Type::RefStruct(_)) {
                    self.mark_current_alloc();
                }
                let field_ids: Vec<AstId> = m.arena.slice(fields).to_vec();
                for fid in field_ids {
                    if let AstNode::StructLitField {
                        name: fname,
                        value,
                    } = *m.arena.get(fid)
                    {
                        let f_expected =
                            self.lookup_struct_field_type(&sty, m.interner.resolve(fname));
                        let _ = self.check_expr(value, f_expected.as_ref());
                    }
                }
                sty
            }
            AstNode::ArrayLit {
                elems,
            } => {
                let elem_ids: Vec<AstId> = m.arena.slice(elems).to_vec();
                let mut elem_ty = Type::Unknown;
                for eid in elem_ids {
                    elem_ty = self.check_expr(eid, None);
                }
                match expected {
                    Some(Type::Slice(e)) => Type::Slice(e.clone()),
                    Some(Type::DynArray(e)) => {
                        self.mark_current_alloc();
                        Type::DynArray(e.clone())
                    }
                    _ => {
                        self.mark_current_alloc();
                        Type::DynArray(Box::new(elem_ty))
                    }
                }
            }
            AstNode::MapLit {
                entries,
            } => {
                self.mark_current_alloc();
                let entry_ids: Vec<AstId> = m.arena.slice(entries).to_vec();
                let mut kt = Type::Unknown;
                let mut vt = Type::Unknown;
                for eid in entry_ids {
                    if let AstNode::MapEntry {
                        key,
                        value,
                    } = *m.arena.get(eid)
                    {
                        kt = self.check_expr(key, None);
                        vt = self.check_expr(value, None);
                    }
                }
                Type::Map(Box::new(kt), Box::new(vt))
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                let obj_ty = self.check_expr(object, None);
                let field_name = m.interner.resolve(field).to_string();
                match obj_ty {
                    Type::Module(target_mod) => {
                        if let Some(&fid) =
                            self.program.module_fns.get(&(target_mod, field_name.clone()))
                        {
                            let is_pub = self.program.functions[fid.0].is_pub;
                            let fn_ty = Type::Fn {
                                params: self.program.functions[fid.0]
                                    .params
                                    .iter()
                                    .map(|p| p.ty.clone())
                                    .collect(),
                                ret: Box::new(self.program.functions[fid.0].ret.clone()),
                            };
                            if !is_pub && target_mod != mod_id {
                                self.err(
                                    mod_id,
                                    "E3004",
                                    format!("function `{field_name}` is private"),
                                    span,
                                );
                            }
                            fn_ty
                        } else if let Some(ty) =
                            self.program.module_types.get(&(target_mod, field_name))
                        {
                            ty.clone()
                        } else {
                            Type::Unknown
                        }
                    }
                    other => {
                        self.lookup_struct_field_type(&other, &field_name).unwrap_or(Type::Unknown)
                    }
                }
            }
            AstNode::Index {
                object,
                index,
            } => {
                let obj_ty = self.check_expr(object, None);
                let _ = self.check_expr(index, None);
                let is_slice_range = matches!(
                    self.module(mod_id).arena.get(index),
                    AstNode::FullRange
                        | AstNode::Binary {
                            op: BinOp::Range | BinOp::RangeInclusive,
                            ..
                        }
                );
                if is_slice_range {
                    match obj_ty {
                        Type::Slice(e) | Type::DynArray(e) => Type::Slice(e),
                        other => other,
                    }
                } else {
                    match obj_ty {
                        Type::Slice(e) | Type::DynArray(e) => *e,
                        Type::Map(_, v) => *v,
                        _ => Type::Unknown,
                    }
                }
            }
            AstNode::Cast {
                expr,
                ty,
            } => {
                let _ = self.check_expr(expr, None);
                self.resolve_type(mod_id, ty)
            }
            AstNode::Call {
                callee,
                args,
                trailing_block,
            } => self.check_call(expr_id, callee, args, trailing_block, span),
            AstNode::TrailingBlock {
                expr,
                block,
            } => {
                let ty = self.check_expr(expr, expected);
                self.check_stmt(block);
                ty
            }
            AstNode::If {
                cond,
                capture,
                then_branch,
                else_branch,
            } => {
                let cty = self.check_expr(cond, None);
                self.push_scope();
                if let Some(cap_sym) = capture {
                    let inner = match cty {
                        Type::Optional(t) | Type::Weak(t) => *t,
                        other => other,
                    };
                    self.define_var(m.interner.resolve(cap_sym).to_string(), inner);
                }
                self.check_stmt(then_branch);
                self.pop_scope();
                if let Some(eb) = else_branch {
                    self.check_stmt(eb);
                }
                Type::Unit
            }
            AstNode::Match {
                scrutinee,
                arms,
            } => {
                let sty = self.check_expr(scrutinee, None);
                let arm_ids: Vec<AstId> = m.arena.slice(arms).to_vec();
                for aid in arm_ids {
                    if let AstNode::MatchArm {
                        pattern,
                        guard,
                        body,
                    } = *m.arena.get(aid)
                    {
                        self.push_scope();
                        self.bind_pattern(pattern, &sty);
                        if let Some(g) = guard {
                            let _ = self.check_expr(g, Some(&Type::Bool));
                        }
                        self.check_stmt(body);
                        self.pop_scope();
                    }
                }
                Type::Unit
            }
            AstNode::Closure {
                params,
                ret_type,
                body,
            } => {
                self.push_scope();
                let mut ptys = Vec::new();
                for &pid in m.arena.slice(params) {
                    if let AstNode::Param {
                        name,
                        ty,
                        ..
                    } = *m.arena.get(pid)
                    {
                        let pty = ty.map_or(Type::I64, |tid| self.resolve_type(mod_id, tid));
                        self.define_var(m.interner.resolve(name).to_string(), pty.clone());
                        ptys.push(pty);
                    }
                }
                let rty = ret_type.map_or(Type::Unknown, |tid| self.resolve_type(mod_id, tid));
                let prev_ret = std::mem::replace(&mut self.current_ret, rty.clone());
                self.check_stmt(body);
                self.current_ret = prev_ret;
                self.pop_scope();
                Type::Fn {
                    params: ptys,
                    ret: Box::new(rty),
                }
            }
            AstNode::Try {
                expr,
            } => {
                let ety = self.check_expr(expr, None);
                match ety {
                    Type::Result(inner) => *inner,
                    other => other,
                }
            }
            AstNode::Catch {
                expr,
                binding,
                handler,
            } => {
                let ety = self.check_expr(expr, expected);
                self.push_scope();
                if let Some(bsym) = binding {
                    self.define_var(
                        m.interner.resolve(bsym).to_string(),
                        Type::BuiltinNamed("Error".to_string()),
                    );
                }
                self.check_stmt(handler);
                self.pop_scope();
                match ety {
                    Type::Result(inner) => *inner,
                    other => other,
                }
            }
            _ => Type::Unknown,
        };

        self.program.expr_types.insert((mod_id, expr_id), ty.clone());
        ty
    }

    fn check_call(
        &mut self,
        call_id: AstId,
        callee: AstId,
        args: AstRange,
        trailing_block: Option<AstId>,
        span: Span,
    ) -> Type {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        let arg_ids: Vec<AstId> = m.arena.slice(args).to_vec();

        // Check special built-in intrinsics: `arena_alloc(val)`, `weak(obj)`, `err(msg)`, `host_*`.
        if let AstNode::Ident(sym) = *m.arena.get(callee) {
            let name = m.interner.resolve(sym);
            if name == "arena_alloc" {
                for &aid in &arg_ids {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *m.arena.get(aid)
                    {
                        let vty = self.check_expr(value, None);
                        if !vty.is_arena_pod() {
                            self.err(
                                mod_id,
                                "E3103",
                                format!(
                                    "cannot allocate non-POD ARC-managed type `{vty}` in FrameArena"
                                ),
                                span,
                            );
                        }
                        return vty;
                    }
                }
                return Type::Unit;
            }
            if name == "weak" {
                if let Some(&aid) = arg_ids.first()
                    && let AstNode::CallArg {
                        value,
                        ..
                    } = *m.arena.get(aid)
                {
                    let vty = self.check_expr(value, None);
                    return Type::Weak(Box::new(vty));
                }
                return Type::Weak(Box::new(Type::Unknown));
            }
            if name == "err" {
                for &aid in &arg_ids {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *m.arena.get(aid)
                    {
                        let _ = self.check_expr(value, Some(&Type::Str));
                    }
                }
                return self.current_ret.clone();
            }
            if name.starts_with("host_") {
                self.mark_current_host_io();
            }
        }

        // Resolve direct function, module-qualified function, or receiver method call.
        let resolved_fn = self.resolve_callee(callee);
        let ret_ty = if let Some(fid) = resolved_fn {
            self.program.call_targets.insert((mod_id, call_id), fid);
            self.record_call_edge(fid);
            let f = self.program.functions[fid.0].clone();
            if !f.is_pub && f.module != mod_id {
                self.err(mod_id, "E3004", format!("function `{}` is private", f.name), span);
            }
            for (i, &aid) in arg_ids.iter().enumerate() {
                if let AstNode::CallArg {
                    name,
                    value,
                } = *m.arena.get(aid)
                {
                    let expected = if let Some(nsym) = name {
                        let nstr = m.interner.resolve(nsym);
                        f.params.iter().find(|p| p.name == nstr).map(|p| &p.ty)
                    } else {
                        f.params.get(i).map(|p| &p.ty)
                    };
                    let _ = self.check_expr(value, expected);
                }
            }
            f.ret
        } else {
            let cty = self.check_expr(callee, None);
            for &aid in &arg_ids {
                if let AstNode::CallArg {
                    value,
                    ..
                } = *m.arena.get(aid)
                {
                    let _ = self.check_expr(value, None);
                }
            }
            match cty {
                Type::Fn {
                    ret,
                    ..
                } => *ret,
                other => other,
            }
        };

        if let Some(tb) = trailing_block {
            self.check_stmt(tb);
        }
        ret_ty
    }

    fn resolve_callee(&mut self, callee: AstId) -> Option<FnId> {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        match *m.arena.get(callee) {
            AstNode::Ident(sym) => {
                let name = m.interner.resolve(sym).to_string();
                self.program.module_fns.get(&(mod_id, name)).copied()
            }
            AstNode::FieldAccess {
                object,
                field,
            } => {
                let obj_ty = self.check_expr(object, None);
                let field_name = m.interner.resolve(field).to_string();
                match obj_ty {
                    Type::Module(target_mod) => {
                        self.program.module_fns.get(&(target_mod, field_name)).copied()
                    }
                    other => self.program.methods.get(&(other, field_name)).copied(),
                }
            }
            _ => None,
        }
    }

    fn lookup_struct_field_type(&self, ty: &Type, field_name: &str) -> Option<Type> {
        let id = match ty {
            Type::Struct(id) | Type::RefStruct(id) | Type::ArenaStruct(id) => *id,
            _ => return None,
        };
        let s = self.program.get_struct(id)?;
        s.fields.iter().find(|f| f.name == field_name).map(|f| f.ty.clone())
    }

    fn bind_pattern(&mut self, pat_id: AstId, scrutinee_ty: &Type) {
        let mod_id = self.current_module;
        let m = self.module(mod_id);
        match *m.arena.get(pat_id) {
            AstNode::Call {
                callee,
                args,
                ..
            } => {
                let variant_name = match *m.arena.get(callee) {
                    AstNode::EnumShorthand {
                        name,
                    }
                    | AstNode::Ident(name) => Some(m.interner.resolve(name).to_string()),
                    _ => None,
                };
                let payload_tys =
                    if let (Some(vname), Type::Enum(eid)) = (variant_name, scrutinee_ty) {
                        self.program
                            .get_enum(*eid)
                            .and_then(|e| e.variants.iter().find(|v| v.name == vname))
                            .map(|v| v.payload.clone())
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                for (i, &aid) in m.arena.slice(args).iter().enumerate() {
                    if let AstNode::CallArg {
                        value,
                        ..
                    } = *m.arena.get(aid)
                        && let AstNode::Ident(bsym) = *m.arena.get(value)
                    {
                        let pty = payload_tys.get(i).cloned().unwrap_or(Type::Unknown);
                        self.define_var(m.interner.resolve(bsym).to_string(), pty);
                    }
                }
            }
            AstNode::Ident(sym) => {
                self.define_var(m.interner.resolve(sym).to_string(), scrutinee_ty.clone());
            }
            _ => {}
        }
    }
}

fn has_arena_cap(m: &LoadedModule, caps: AstRange) -> bool {
    for &cid in m.arena.slice(caps) {
        if let AstNode::Capability {
            kind: CapabilityKind::Custom(sym),
        } = *m.arena.get(cid)
            && m.interner.resolve(sym) == "arena"
        {
            return true;
        }
    }
    false
}

fn types_compatible(expected: &Type, found: &Type) -> bool {
    if expected == found
        || matches!(expected, Type::Unknown | Type::Error)
        || matches!(found, Type::Unknown | Type::Error)
    {
        return true;
    }
    if expected.is_int() && found.is_int() {
        return true;
    }
    if expected.is_float() && found.is_float() {
        return true;
    }
    if let Type::Optional(inner) = expected {
        return types_compatible(inner, found);
    }
    if let Type::Result(inner) = expected {
        return types_compatible(inner, found);
    }
    false
}
