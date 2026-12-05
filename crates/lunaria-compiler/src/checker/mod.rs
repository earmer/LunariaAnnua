//! Static type checker and value-struct recursion verifier.

mod decls;
mod expr;
mod stmt;

use std::collections::{HashMap, HashSet};

use lunaria_syntax::{AstId, Span};

use crate::diagnostic::CompilerDiagnostics;
use crate::resolver::{LoadedModule, ModuleGraph};
use crate::types::{ModuleId, StructKind, Type, TypeDefId};

/// Unique identifier for a function or method across the entire [`ModuleGraph`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct FnId(pub usize);

/// Unique identifier for a local variable, parameter, loop, or capture binding.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct LocalId(pub u32);

/// Metadata for a local binding allocated during type checking.
#[derive(Clone, Debug)]
pub struct LocalDef {
    pub id: LocalId,
    pub name: String,
    pub ty: Type,
    pub is_mut: bool,
    pub span: Span,
}

/// Resolution target for an `AstNode::Ident` expression.
#[derive(Clone, Debug)]
pub enum IdentTarget {
    Local(LocalId),
    Fn(FnId),
    ModuleConst {
        module: ModuleId,
        name: String,
    },
}

/// Builtin function/method calls resolved once by the type checker.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BuiltinCall {
    Len,
    StrSlice,
    ArrayPush,
    MapGet,
}

/// Explicit resolution of an `AstNode::Call` recorded by the type checker.
#[derive(Clone, Debug)]
pub enum ResolvedCall {
    UserFn {
        fn_id: FnId,
    },
    HostFn {
        fn_id: FnId,
        host_name: String,
    },
    Builtin(BuiltinCall),
}

/// Explicit resolution of an `AstNode::FieldAccess` recorded by the type checker.
#[derive(Clone, Debug)]
pub enum FieldTarget {
    StructField {
        struct_ty: Type,
        field_idx: u16,
    },
    BuiltinLen,
}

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

/// Function parameter metadata.
#[derive(Clone, Debug)]
pub struct ParamInfo {
    pub name: String,
    pub ty: Type,
}

/// Top-level function metadata.
#[derive(Clone, Debug)]
pub struct FnInfo {
    pub id: FnId,
    pub module: ModuleId,
    pub ast_id: AstId,
    pub name: String,
    pub is_pub: bool,
    pub is_host: bool,
    pub params: Vec<ParamInfo>,
    pub ret: Type,
    pub span: Span,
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
#[derive(Clone, Debug)]
pub enum FieldAccessKind {
    StructField {
        struct_ty: Type,
        field: String,
    },
    BuiltinLen,
}

/// Type-checked program metadata produced by [`check_program`].
#[derive(Debug, Default)]
pub struct CheckedProgram {
    pub structs: Vec<StructInfo>,
    pub functions: Vec<FnInfo>,
    pub struct_map: HashMap<TypeDefId, usize>,
    pub expr_types: HashMap<(ModuleId, AstId), Type>,
    pub call_targets: HashMap<(ModuleId, AstId), FnId>,
    pub field_accesses: HashMap<(ModuleId, AstId), FieldAccessKind>,
    pub local_defs: Vec<LocalDef>,
    pub decl_locals: HashMap<(ModuleId, AstId), LocalId>,
    pub ident_resolutions: HashMap<(ModuleId, AstId), IdentTarget>,
    pub resolved_calls: HashMap<(ModuleId, AstId), ResolvedCall>,
    pub field_targets: HashMap<(ModuleId, AstId), FieldTarget>,
    /// Pre-resolved field indices for `AstNode::StructLitField` nodes: `(ModuleId, AstId) -> field_idx`.
    pub struct_lit_fields: HashMap<(ModuleId, AstId), u16>,
    /// Per-module top-level type symbols: `(ModuleId, name) -> Type`.
    pub module_types: HashMap<(ModuleId, String), Type>,
    /// Per-module top-level function symbols: `(ModuleId, name) -> FnId`.
    pub module_fns: HashMap<(ModuleId, String), FnId>,
    /// Per-module top-level `const` declarations: `(ModuleId, name) -> ConstInfo`.
    pub module_consts: HashMap<(ModuleId, String), ConstInfo>,
}

impl CheckedProgram {
    /// Looks up a struct definition by `TypeDefId`.
    pub fn get_struct(&self, id: TypeDefId) -> Option<&StructInfo> {
        self.struct_map.get(&id).map(|&i| &self.structs[i])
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

/// Runs static type checking and value-struct recursion verification over `graph`.
pub fn check_program(graph: &ModuleGraph, diags: &mut CompilerDiagnostics) -> CheckedProgram {
    let mut checker = TypeChecker::new(graph, diags);
    checker.collect_type_names();
    checker.collect_declarations();
    checker.check_arena_pod_isolation();
    checker.check_all_bodies();
    checker.program
}

pub(super) const MAX_RECURSION_DEPTH: usize = 512;

pub(super) struct TypeChecker<'a> {
    pub(super) graph: &'a ModuleGraph,
    pub(super) diags: &'a mut CompilerDiagnostics,
    pub(super) program: CheckedProgram,
    /// Per-function scopes during body checking: `name -> (LocalId, Type, is_mut, is_const)`.
    pub(super) scopes: Vec<HashMap<String, (LocalId, Type, bool, bool)>>,
    pub(super) current_module: ModuleId,
    pub(super) current_fn: Option<FnId>,
    pub(super) current_ret: Type,
    pub(super) depth: usize,
    pub(super) loop_depth: usize,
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
            loop_depth: 0,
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

    pub(super) fn check_arena_pod_isolation(&mut self) {
        let structs_snapshot: Vec<StructInfo> = self.program.structs.clone();
        for s in &structs_snapshot {
            if s.kind == StructKind::Value {
                for f in &s.fields {
                    if self.has_recursive_layout(&f.ty, s.id) {
                        self.err(
                            s.id.module,
                            "E3105",
                            format!("struct `{}` embeds itself inline", s.name),
                            f.span,
                        );
                    }
                }
            }
        }
    }

    fn has_recursive_layout(&self, ty: &Type, id: TypeDefId) -> bool {
        let mut pending = vec![ty];
        let mut visited = HashSet::new();
        while let Some(field) = pending.pop() {
            match field {
                Type::Struct(target) if *target == id => return true,
                Type::Struct(target) if visited.insert(*target) => {
                    if let Some(info) = self.program.get_struct(*target) {
                        pending.extend(info.fields.iter().map(|field| &field.ty));
                    }
                }
                Type::Optional(inner) => pending.push(inner),
                _ => {}
            }
        }
        false
    }

    pub(super) fn with_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        self.scopes.push(HashMap::new());
        let r = f(self);
        self.scopes.pop();
        r
    }

    pub(super) fn lookup_local(&self, name: &str) -> Option<(LocalId, Type, bool, bool)> {
        self.scopes.iter().rev().find_map(|s| s.get(name).cloned())
    }

    pub(super) fn define_local(
        &mut self,
        name: String,
        ty: Type,
        is_mut: bool,
        is_const: bool,
        span: Span,
    ) -> LocalId {
        let id = LocalId(self.program.local_defs.len() as u32);
        self.program.local_defs.push(LocalDef {
            id,
            name: name.clone(),
            ty: ty.clone(),
            is_mut,
            span,
        });
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name, (id, ty, is_mut, is_const));
        }
        id
    }

    pub(super) fn lookup_struct_field_type(&self, ty: &Type, field_name: &str) -> Option<Type> {
        let id = match ty {
            Type::Struct(id) | Type::RefStruct(id) => *id,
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
            Type::Optional(inner) => types_compatible(inner, found),
            _ => false,
        }
}
