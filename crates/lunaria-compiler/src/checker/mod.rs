//! Static type checker, Arena POD isolation verifier, and transitive call-graph capability guards.

mod capabilities;
mod decls;
mod expr;
mod stmt;

use std::collections::HashMap;

use lunaria_syntax::{AstId, CapabilityKind, Span};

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

/// Top-level `const` declaration metadata.
#[derive(Clone, Debug)]
pub struct ConstInfo {
    pub module: ModuleId,
    pub ast_id: AstId,
    pub init: AstId,
    pub name: String,
    pub is_pub: bool,
    pub ty: Type,
    pub span: Span,
}

/// Explicit resolution of an `AstNode::FieldAccess` recorded by the type checker.
///
/// Only the cases the lowerer actually dispatches on are recorded; everything else is
/// fully checked (with its own diagnostic) and lowers to "unsupported construct".
#[derive(Clone, Debug)]
pub enum FieldAccessKind {
    StructField {
        struct_ty: Type,
        field: String,
    },
    EnumVariant {
        tag: u32,
    },
    ModuleConst {
        module: ModuleId,
        name: String,
    },
    BuiltinLen,
}

/// Type-checked program metadata produced by [`check_program`].
#[derive(Debug, Default)]
pub struct CheckedProgram {
    pub structs: Vec<StructInfo>,
    pub enums: Vec<EnumInfo>,
    pub interfaces: Vec<InterfaceInfo>,
    pub functions: Vec<FnInfo>,
    pub struct_map: HashMap<TypeDefId, usize>,
    pub enum_map: HashMap<TypeDefId, usize>,
    pub expr_types: HashMap<(ModuleId, AstId), Type>,
    pub call_targets: HashMap<(ModuleId, AstId), FnId>,
    pub field_accesses: HashMap<(ModuleId, AstId), FieldAccessKind>,
    /// Per-module top-level type symbols: `(ModuleId, name) -> Type`.
    pub module_types: HashMap<(ModuleId, String), Type>,
    /// Per-module top-level function symbols: `(ModuleId, name) -> FnId`.
    pub module_fns: HashMap<(ModuleId, String), FnId>,
    /// Per-module top-level `const` declarations: `(ModuleId, name) -> ConstInfo`.
    pub module_consts: HashMap<(ModuleId, String), ConstInfo>,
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

    /// Tag of `variant` in enum `id`.
    ///
    /// Single variant-name resolution shared by `FieldAccessKind::EnumVariant` recording
    /// and `EnumShorthand` lowering.
    pub fn enum_variant_tag(&self, id: TypeDefId, variant: &str) -> Option<u32> {
        self.get_enum(id)?.variants.iter().find(|v| v.name == variant).map(|v| v.tag)
    }

    /// Returns the inferred type of an AST node if recorded.
    pub fn expr_type(&self, module: ModuleId, id: AstId) -> Option<&Type> {
        self.expr_types.get(&(module, id))
    }

    /// Returns the resolved kind of a `FieldAccess` node if recorded.
    pub fn field_access_kind(&self, module: ModuleId, id: AstId) -> Option<&FieldAccessKind> {
        self.field_accesses.get(&(module, id))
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

pub(super) const MAX_RECURSION_DEPTH: usize = 512;

pub(super) struct TypeChecker<'a> {
    pub(super) graph: &'a ModuleGraph,
    pub(super) diags: &'a mut CompilerDiagnostics,
    pub(super) program: CheckedProgram,
    /// Per-function scopes during body checking: `name -> (Type, is_const)`.
    pub(super) scopes: Vec<HashMap<String, (Type, bool)>>,
    pub(super) current_module: ModuleId,
    pub(super) current_fn: Option<FnId>,
    pub(super) current_ret: Type,
    pub(super) depth: usize,
}

impl<'a> TypeChecker<'a> {
    fn new(graph: &'a ModuleGraph, diags: &'a mut CompilerDiagnostics) -> Self {
        Self {
            graph,
            diags,
            program: CheckedProgram::default(),
            scopes: Vec::new(),
            current_module: graph.entry,
            current_fn: None,
            current_ret: Type::Unit,
            depth: 0,
        }
    }

    pub(super) fn module(&self, id: ModuleId) -> &'a LoadedModule {
        self.graph.get(id)
    }

    pub(super) fn sym(&self, id: ModuleId, s: lunaria_syntax::Symbol) -> String {
        self.module(id).interner.resolve(s).to_string()
    }

    pub(super) fn err(&mut self, module: ModuleId, code: &str, msg: impl Into<String>, span: Span) {
        let m = self.module(module);
        self.diags.error(&m.path, m.source.as_bytes(), code, msg, span);
    }

    pub(super) fn fn_signature_type(&self, fid: FnId) -> Type {
        let f = &self.program.functions[fid.0];
        Type::Fn {
            params: f.params.iter().map(|p| p.ty.clone()).collect(),
            ret: Box::new(f.ret.clone()),
        }
    }

    pub(super) fn check_fn_visibility(
        &mut self,
        mod_id: ModuleId,
        target_mod: ModuleId,
        is_pub: bool,
        name: &str,
        span: Span,
    ) {
        if !is_pub && target_mod != mod_id {
            self.err(mod_id, "E3004", format!("function `{name}` is private"), span);
        }
    }

    pub(super) fn check_type_visibility(&mut self, mod_id: ModuleId, ty: &Type, span: Span) {
        let (target_mod, is_pub, kind, name) = match *ty {
            Type::Struct(id) | Type::RefStruct(id) | Type::ArenaStruct(id) => {
                if let Some(info) = self.program.get_struct(id) {
                    (id.module, info.is_pub, "struct", info.name.clone())
                } else {
                    return;
                }
            }
            Type::Enum(id) => {
                if let Some(info) = self.program.get_enum(id) {
                    (id.module, info.is_pub, "enum", info.name.clone())
                } else {
                    return;
                }
            }
            Type::Interface(id) => {
                if let Some(info) = self.program.interfaces.iter().find(|i| i.id == id) {
                    (id.module, info.is_pub, "interface", info.name.clone())
                } else {
                    return;
                }
            }
            _ => return,
        };
        if !is_pub && target_mod != mod_id {
            self.err(mod_id, "E3004", format!("{kind} `{name}` is private"), span);
        }
    }

    pub(super) fn check_field_visibility(
        &mut self,
        mod_id: ModuleId,
        struct_ty: &Type,
        field_name: &str,
        span: Span,
    ) {
        let id = match *struct_ty {
            Type::Struct(id) | Type::RefStruct(id) | Type::ArenaStruct(id) => id,
            _ => return,
        };
        if id.module == mod_id {
            return;
        }
        if let Some(info) = self.program.get_struct(id)
            && let Some(f) = info.fields.iter().find(|f| f.name == field_name)
            && !f.is_pub
        {
            self.err(
                mod_id,
                "E3004",
                format!("field `{field_name}` of struct `{}` is private", info.name),
                span,
            );
        }
    }

    pub(super) fn contains_type(&self, ty: &Type, predicate: fn(&Type) -> bool) -> bool {
        let mut pending = vec![ty];
        let mut visited = std::collections::HashSet::new();
        while let Some(ty) = pending.pop() {
            if predicate(ty) {
                return true;
            }
            match ty {
                Type::Struct(id) if visited.insert(*id) => {
                    if let Some(info) = self.program.get_struct(*id) {
                        pending.extend(info.fields.iter().map(|field| &field.ty));
                    }
                }
                Type::Optional(inner)
                | Type::Result(inner)
                | Type::DynArray(inner)
                | Type::Slice(inner) => pending.push(inner),
                Type::Map(key, value) => {
                    pending.push(key);
                    pending.push(value);
                }
                _ => {}
            }
        }
        false
    }

    pub(super) fn mark_current_alloc(&mut self) {
        if let Some(fid) = self.current_fn {
            self.program.functions[fid.0].direct_alloc = true;
        }
    }

    pub(super) fn mark_current_host_io(&mut self) {
        if let Some(fid) = self.current_fn {
            self.program.functions[fid.0].direct_host_io = true;
        }
    }

    pub(super) fn record_call_edge(&mut self, callee: FnId) {
        if let Some(fid) = self.current_fn {
            let list = &mut self.program.functions[fid.0].callees;
            if !list.contains(&callee) {
                list.push(callee);
            }
        }
    }

    pub(super) fn with_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.scopes.push(HashMap::new());
        let r = f(self);
        self.scopes.pop();
        r
    }

    pub(super) fn is_const_var(&self, mod_id: ModuleId, name: &str) -> bool {
        for scope in self.scopes.iter().rev() {
            if let Some(&(_, is_const)) = scope.get(name) {
                return is_const;
            }
        }
        self.program.module_consts.contains_key(&(mod_id, name.to_owned()))
    }

    pub(super) fn define_binding(&mut self, name: String, ty: Type, is_const: bool) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name, (ty, is_const));
        }
    }

    pub(super) fn define_var(&mut self, name: String, ty: Type) {
        self.define_binding(name, ty, false);
    }

    pub(super) fn lookup_var(&self, name: &str) -> Option<Type> {
        self.scopes.iter().rev().find_map(|s| s.get(name).map(|(ty, _)| ty.clone()))
    }

    pub(super) fn lookup_struct_field_type(&self, ty: &Type, field_name: &str) -> Option<Type> {
        let id = match ty {
            Type::Struct(id) | Type::RefStruct(id) | Type::ArenaStruct(id) => *id,
            _ => return None,
        };
        let s = self.program.get_struct(id)?;
        s.fields.iter().find(|f| f.name == field_name).map(|f| f.ty.clone())
    }
}

pub(super) fn types_compatible(expected: &Type, found: &Type) -> bool {
    expected == found
        || matches!(expected, Type::Unknown | Type::Error)
        || matches!(found, Type::Unknown | Type::Error)
        || (expected.is_int() && found.is_int())
        || (expected.is_float() && found.is_float())
        || match expected {
            Type::Optional(inner) | Type::Result(inner) => types_compatible(inner, found),
            _ => false,
        }
}
