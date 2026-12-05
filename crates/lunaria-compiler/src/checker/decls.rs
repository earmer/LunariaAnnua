//! Declaration collection (Passes 1 & 2) and type-expression resolution.

use lunaria_syntax::{AstId, AstNode, AstRange, CapabilityKind, Span};

use super::{ConstInfo, FieldInfo, FnId, FnInfo, ParamInfo, StructInfo, TypeChecker};
use crate::resolver::LoadedModule;
use crate::types::{ModuleId, StructKind, Type, TypeDefId};

impl<'a> TypeChecker<'a> {
    /// Pass 1: Register all nominal type names so forward references and cross-module types resolve.
    pub(super) fn collect_type_names(&mut self) {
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
                let id = TypeDefId {
                    module: mod_id,
                    index: type_idx,
                };
                let entry = match *m.arena.get(item_id) {
                    AstNode::StructDecl {
                        is_ref,
                        name,
                        ..
                    } => {
                        let ty = if is_ref {
                            Type::RefStruct(id)
                        } else {
                            Type::Struct(id)
                        };
                        Some((name, ty))
                    }
                    _ => None,
                };
                if let Some((name, ty)) = entry {
                    type_idx += 1;
                    self.program.module_types.insert((mod_id, m.interner.resolve(name).into()), ty);
                }
            }
        }
    }

    /// Pass 2: Resolve field types, enum variants, interfaces, and function signatures.
    pub(super) fn collect_declarations(&mut self) {
        for &mod_id in &self.graph.topo_order {
            let m = self.module(mod_id);
            let AstNode::Module {
                items,
            } = *m.arena.get(m.root)
            else {
                continue;
            };
            for item_id in m.arena.slice(items).to_vec() {
                match *self.module(mod_id).arena.get(item_id) {
                    AstNode::Import {
                        ..
                    } => {
                        let span = self.module(mod_id).arena.span(item_id);
                        self.err(
                            mod_id,
                            "E3900",
                            "unsupported syntax: `import` declarations",
                            span,
                        );
                    }
                    AstNode::StructDecl {
                        ..
                    } => self.collect_struct_decl(mod_id, item_id),
                    AstNode::EnumDecl {
                        ..
                    } => {
                        let span = self.module(mod_id).arena.span(item_id);
                        self.err(mod_id, "E3900", "unsupported syntax: `enum` declarations", span);
                    }
                    AstNode::InterfaceDecl {
                        ..
                    } => {
                        let span = self.module(mod_id).arena.span(item_id);
                        self.err(
                            mod_id,
                            "E3900",
                            "unsupported syntax: `interface` declarations",
                            span,
                        );
                    }
                    AstNode::FnDecl {
                        ..
                    } => self.collect_fn_decl(mod_id, item_id),
                    AstNode::ConstDecl {
                        ..
                    } => self.collect_const_decl(mod_id, item_id),
                    _ => {}
                }
            }
        }
    }

    fn collect_struct_decl(&mut self, mod_id: ModuleId, item_id: AstId) {
        let m = self.module(mod_id);
        let span = m.arena.span(item_id);
        let AstNode::StructDecl {
            is_pub,
            is_ref: _,
            name,
            caps,
            fields,
        } = *m.arena.get(item_id)
        else {
            return;
        };
        let name_str = self.sym(mod_id, name);
        let Some(ty) = self.program.module_types.get(&(mod_id, name_str.clone())).cloned() else {
            return;
        };
        let (id, kind) = match ty {
            Type::Struct(id) => (id, StructKind::Value),
            Type::RefStruct(id) => (id, StructKind::Ref),
            _ => return,
        };
        if has_arena_cap(m, caps) {
            self.err(
                mod_id,
                "E3900",
                format!("unsupported `@arena` capability on struct `{name_str}`"),
                span,
            );
        }
        let field_ids = m.arena.slice(fields).to_vec();
        let mut seen_fields = std::collections::HashSet::new();
        let fields = field_ids
            .into_iter()
            .filter_map(|fid| {
                let AstNode::FieldDecl {
                    is_pub: f_pub,
                    name: fname,
                    ty: fty_id,
                    default,
                } = *self.module(mod_id).arena.get(fid)
                else {
                    return None;
                };
                let fspan = self.module(mod_id).arena.span(fid);
                if default.is_some() {
                    self.err(
                        mod_id,
                        "E3900",
                        "unsupported syntax: default struct field values",
                        fspan,
                    );
                }
                let fname_str = self.sym(mod_id, fname);
                if !seen_fields.insert(fname_str.clone()) {
                    self.err(
                        mod_id,
                        "E3016",
                        format!("duplicate field `{fname_str}` in struct `{name_str}`"),
                        fspan,
                    );
                    return None;
                }
                Some(FieldInfo {
                    name: fname_str,
                    is_pub: f_pub,
                    ty: self.resolve_type(mod_id, fty_id),
                    span: fspan,
                })
            })
            .collect();
        let idx = self.program.structs.len();
        self.program.structs.push(StructInfo {
            id,
            name: name_str,
            kind,
            is_pub,
            fields,
            span,
        });
        self.program.struct_map.insert(id, idx);
    }

    fn collect_fn_decl(&mut self, mod_id: ModuleId, item_id: AstId) {
        let m = self.module(mod_id);
        let span = m.arena.span(item_id);
        let AstNode::FnDecl {
            is_pub,
            is_inline,
            receiver,
            name,
            caps,
            params,
            ret_type,
            ..
        } = *m.arena.get(item_id)
        else {
            return;
        };
        let fn_name = self.sym(mod_id, name);
        let caps: Vec<CapabilityKind> = m
            .arena
            .slice(caps)
            .iter()
            .filter_map(|&cid| match *m.arena.get(cid) {
                AstNode::Capability {
                    kind,
                } => Some(kind),
                _ => None,
            })
            .collect();
        if is_inline {
            self.err(
                mod_id,
                "E3900",
                format!("unsupported syntax: inline function `{fn_name}`"),
                span,
            );
        }
        if receiver.is_some() {
            self.err(
                mod_id,
                "E3900",
                format!("unsupported syntax: method receiver on `{fn_name}`"),
                span,
            );
        }
        for &cap in &caps {
            if cap != CapabilityKind::Host {
                self.err(
                    mod_id,
                    "E3900",
                    format!("unsupported capability annotation on `{fn_name}`"),
                    span,
                );
            }
        }
        let param_ids = self.module(mod_id).arena.slice(params).to_vec();
        let mut seen_params = std::collections::HashSet::new();
        let params: Vec<ParamInfo> = param_ids
            .into_iter()
            .filter_map(|pid| {
                let AstNode::Param {
                    name: pname,
                    ty,
                    default,
                } = *self.module(mod_id).arena.get(pid)
                else {
                    return None;
                };
                let pspan = self.module(mod_id).arena.span(pid);
                if default.is_some() {
                    self.err(
                        mod_id,
                        "E3900",
                        "unsupported syntax: default parameter values",
                        pspan,
                    );
                }
                let pname_str = self.sym(mod_id, pname);
                if !seen_params.insert(pname_str.clone()) {
                    self.err(
                        mod_id,
                        "E3016",
                        format!("duplicate parameter `{pname_str}` in function `{fn_name}`"),
                        pspan,
                    );
                }
                Some(ParamInfo {
                    name: pname_str,
                    ty: ty.map_or(Type::Unknown, |tid| self.resolve_type(mod_id, tid)),
                })
            })
            .collect();
        let ret = ret_type.map_or(Type::Unit, |tid| self.resolve_type(mod_id, tid));
        let is_host = caps.contains(&CapabilityKind::Host);
        if is_host {
            let is_valid_host_param =
                |t: &Type| matches!(t, Type::I64 | Type::F64 | Type::Bool | Type::Str);
            let is_valid_host_ret = |t: &Type| matches!(t, Type::Unit) || is_valid_host_param(t);
            for p in &params {
                if !is_valid_host_param(&p.ty) {
                    self.err(
                        mod_id,
                        "E3015",
                        format!("unsupported parameter type `{}` for `@host fn {fn_name}`", p.ty),
                        span,
                    );
                }
            }
            if !is_valid_host_ret(&ret) {
                self.err(
                    mod_id,
                    "E3015",
                    format!("unsupported return type `{ret}` for `@host fn {fn_name}`"),
                    span,
                );
            }
        }
        if self.program.module_fns.contains_key(&(mod_id, fn_name.clone())) {
            self.err(mod_id, "E3016", format!("duplicate function `{fn_name}` in module"), span);
            return;
        }
        let fn_id = FnId(self.program.functions.len());
        self.program.functions.push(FnInfo {
            id: fn_id,
            module: mod_id,
            ast_id: item_id,
            name: fn_name.clone(),
            is_pub,
            is_host,
            params,
            ret,
            span,
        });
        self.program.module_fns.insert((mod_id, fn_name), fn_id);
    }

    fn collect_const_decl(&mut self, mod_id: ModuleId, item_id: AstId) {
        let m = self.module(mod_id);
        let span = m.arena.span(item_id);
        let AstNode::ConstDecl {
            is_pub,
            name,
            ty,
            init,
        } = *m.arena.get(item_id)
        else {
            return;
        };
        let name_str = self.sym(mod_id, name);
        let Some(init_id) = init else {
            self.err(mod_id, "E3010", format!("const `{name_str}` requires an initializer"), span);
            return;
        };
        let declared_ty = ty.map(|tid| self.resolve_type(mod_id, tid));
        let prev_mod = self.current_module;
        self.current_module = mod_id;
        let inferred_ty = self.check_expr(init_id, declared_ty.as_ref());
        self.current_module = prev_mod;
        let final_ty = declared_ty.unwrap_or(inferred_ty);
        self.program.module_consts.insert(
            (mod_id, name_str.clone()),
            ConstInfo {
                module: mod_id,
                ast_id: item_id,
                init: init_id,
                name: name_str,
                is_pub,
                ty: final_ty,
                span,
            },
        );
    }

    pub(super) fn resolve_type(&mut self, mod_id: ModuleId, ty_id: AstId) -> Type {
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
                        AstNode::Ident(sym) => Some(self.sym(mod_id, sym)),
                        _ => None,
                    })
                    .collect();
                self.resolve_named_type(mod_id, &segs, m.arena.span(ty_id))
            }
            AstNode::TypeSlice {
                ..
            } => {
                let span = m.arena.span(ty_id);
                self.err(mod_id, "E3900", "unsupported type: slice `[]T`", span);
                Type::Error
            }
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
                ..
            } => {
                let span = m.arena.span(ty_id);
                self.err(mod_id, "E3900", "unsupported type: result type `!T`", span);
                Type::Error
            }
            AstNode::TypeWeak {
                ..
            } => {
                let span = m.arena.span(ty_id);
                self.err(mod_id, "E3900", "unsupported type: `weak ?T`", span);
                Type::Error
            }
            AstNode::TypeFn {
                ..
            } => {
                let span = m.arena.span(ty_id);
                self.err(mod_id, "E3900", "unsupported type: function type `fn(...)`", span);
                Type::Error
            }
            _ => Type::Unknown,
        }
    }

    fn resolve_named_type(&mut self, mod_id: ModuleId, segs: &[String], span: Span) -> Type {
        const PRIMS: &[(&str, Type)] = &[
            ("bool", Type::Bool),
            ("i64", Type::I64),
            ("f64", Type::F64),
            ("str", Type::Str),
            ("unit", Type::Unit),
            ("void", Type::Unit),
        ];
        const REMOVED_PRIMS: &[&str] = &["u8", "u32", "i32", "u64", "f32", "RID"];
        if segs.len() == 1 {
            let name = segs[0].as_str();
            if REMOVED_PRIMS.contains(&name) {
                self.err(mod_id, "E3900", format!("unsupported type `{name}`"), span);
                return Type::Error;
            }
            if let Some((_, ty)) = PRIMS.iter().find(|(n, _)| *n == name) {
                return ty.clone();
            }
            if let Some(ty) = self.program.module_types.get(&(mod_id, name.to_string())) {
                return ty.clone();
            }
            self.err(mod_id, "E3001", format!("unknown type `{name}`"), span);
            return Type::Error;
        }
        let joined = segs.join(".");
        self.err(mod_id, "E3001", format!("unknown type `{joined}`"), span);
        Type::Error
    }
}

fn has_arena_cap(m: &LoadedModule, caps: AstRange) -> bool {
    m.arena.slice(caps).iter().any(|&cid| {
        matches!(
            *m.arena.get(cid),
            AstNode::Capability {
                kind: CapabilityKind::Custom(sym),
            } if m.interner.resolve(sym) == "arena"
        )
    })
}
