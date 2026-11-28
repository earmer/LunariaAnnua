//! Declaration collection (Passes 1 & 2) and type-expression resolution.

use lunaria_syntax::{AstId, AstNode, AstRange, CapabilityKind, Span};

use super::{
    ConstInfo, EnumInfo, FieldInfo, FnId, FnInfo, InterfaceInfo, ParamInfo, StructInfo,
    TypeChecker, VariantInfo,
};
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
                        caps,
                        ..
                    } => {
                        let ty = if has_arena_cap(m, caps) {
                            Type::ArenaStruct(id)
                        } else if is_ref {
                            Type::RefStruct(id)
                        } else {
                            Type::Struct(id)
                        };
                        Some((name, ty))
                    }
                    AstNode::EnumDecl {
                        name,
                        ..
                    } => Some((name, Type::Enum(id))),
                    AstNode::InterfaceDecl {
                        name,
                        ..
                    } => Some((name, Type::Interface(id))),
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
                    AstNode::StructDecl {
                        ..
                    } => self.collect_struct_decl(mod_id, item_id),
                    AstNode::EnumDecl {
                        ..
                    } => self.collect_enum_decl(mod_id, item_id),
                    AstNode::InterfaceDecl {
                        ..
                    } => self.collect_interface_decl(mod_id, item_id),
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
            is_ref,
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
            Type::ArenaStruct(id) => (id, StructKind::Arena),
            _ => return,
        };
        if is_ref && has_arena_cap(m, caps) {
            self.err(
                mod_id,
                "E3100",
                format!("struct `{name_str}` cannot be both `ref` and `@arena`"),
                span,
            );
        }
        let field_ids = m.arena.slice(fields).to_vec();
        let fields = field_ids
            .into_iter()
            .filter_map(|fid| {
                let AstNode::FieldDecl {
                    is_pub: f_pub,
                    name: fname,
                    ty: fty_id,
                    ..
                } = *self.module(mod_id).arena.get(fid)
                else {
                    return None;
                };
                Some(FieldInfo {
                    name: self.sym(mod_id, fname),
                    is_pub: f_pub,
                    ty: self.resolve_type(mod_id, fty_id),
                    span: self.module(mod_id).arena.span(fid),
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

    fn collect_enum_decl(&mut self, mod_id: ModuleId, item_id: AstId) {
        let m = self.module(mod_id);
        let span = m.arena.span(item_id);
        let AstNode::EnumDecl {
            is_pub,
            name,
            variants,
        } = *m.arena.get(item_id)
        else {
            return;
        };
        let name_str = self.sym(mod_id, name);
        let Some(Type::Enum(id)) =
            self.program.module_types.get(&(mod_id, name_str.clone())).cloned()
        else {
            return;
        };
        let var_ids = m.arena.slice(variants).to_vec();
        let variants = var_ids
            .into_iter()
            .enumerate()
            .filter_map(|(tag, vid)| {
                let AstNode::EnumVariant {
                    name: vname,
                    payload,
                } = *self.module(mod_id).arena.get(vid)
                else {
                    return None;
                };
                let p_ids = self.module(mod_id).arena.slice(payload).to_vec();
                let payload = p_ids.into_iter().map(|p| self.resolve_type(mod_id, p)).collect();
                Some(VariantInfo {
                    name: self.sym(mod_id, vname),
                    tag: tag as u32,
                    payload,
                })
            })
            .collect();
        let idx = self.program.enums.len();
        self.program.enums.push(EnumInfo {
            id,
            name: name_str,
            is_pub,
            variants,
            span,
        });
        self.program.enum_map.insert(id, idx);
    }

    fn collect_interface_decl(&mut self, mod_id: ModuleId, item_id: AstId) {
        let m = self.module(mod_id);
        let AstNode::InterfaceDecl {
            is_pub,
            name,
            methods,
        } = *m.arena.get(item_id)
        else {
            return;
        };
        let name_str = self.sym(mod_id, name);
        let Some(Type::Interface(id)) =
            self.program.module_types.get(&(mod_id, name_str.clone())).cloned()
        else {
            return;
        };
        let methods = m
            .arena
            .slice(methods)
            .iter()
            .filter_map(|&mid| match *m.arena.get(mid) {
                AstNode::InterfaceMethod {
                    name: mname,
                    ..
                } => Some(self.sym(mod_id, mname)),
                _ => None,
            })
            .collect();
        self.program.interfaces.push(InterfaceInfo {
            id,
            name: name_str,
            is_pub,
            methods,
        });
    }

    fn collect_fn_decl(&mut self, mod_id: ModuleId, item_id: AstId) {
        let m = self.module(mod_id);
        let span = m.arena.span(item_id);
        let AstNode::FnDecl {
            is_pub,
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
        let recv_ty = receiver.and_then(|rid| match *m.arena.get(rid) {
            AstNode::Param {
                ty: Some(ty_id),
                ..
            } => Some(self.resolve_type(mod_id, ty_id)),
            _ => None,
        });
        let param_ids = self.module(mod_id).arena.slice(params).to_vec();
        let params: Vec<ParamInfo> = param_ids
            .into_iter()
            .filter_map(|pid| {
                let AstNode::Param {
                    name: pname,
                    ty,
                    ..
                } = *self.module(mod_id).arena.get(pid)
                else {
                    return None;
                };
                Some(ParamInfo {
                    name: self.sym(mod_id, pname),
                    ty: ty.map_or(Type::Unknown, |tid| self.resolve_type(mod_id, tid)),
                })
            })
            .collect();
        let ret = ret_type.map_or(Type::Unit, |tid| self.resolve_type(mod_id, tid));
        let is_host = caps.iter().any(|c| {
            matches!(c, CapabilityKind::Custom(sym) if self.module(mod_id).interner.resolve(*sym) == "host")
        });
        if is_host {
            let is_valid_host_param = |t: &Type| {
                matches!(
                    t,
                    Type::I64
                        | Type::U64
                        | Type::I32
                        | Type::U8
                        | Type::F64
                        | Type::F32
                        | Type::Bool
                        | Type::Str
                        | Type::Rid
                )
            };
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
        let fn_id = FnId(self.program.functions.len());
        let is_host_io = m.is_builtin && matches!(m.name.as_str(), "std.fs" | "std.io");
        self.program.functions.push(FnInfo {
            id: fn_id,
            module: mod_id,
            ast_id: item_id,
            name: fn_name.clone(),
            receiver_type: recv_ty.clone(),
            is_pub,
            caps,
            params,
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
            } => Type::Fn {
                params: m
                    .arena
                    .slice(params)
                    .iter()
                    .map(|&pid| self.resolve_type(mod_id, pid))
                    .collect(),
                ret: Box::new(ret.map_or(Type::Unit, |rid| self.resolve_type(mod_id, rid))),
            },
            _ => Type::Unknown,
        }
    }

    fn resolve_named_type(&mut self, mod_id: ModuleId, segs: &[String], span: Span) -> Type {
        const PRIMS: &[(&str, Type)] = &[
            ("bool", Type::Bool),
            ("u8", Type::U8),
            ("u32", Type::U64),
            ("i32", Type::I32),
            ("i64", Type::I64),
            ("u64", Type::U64),
            ("f32", Type::F32),
            ("f64", Type::F64),
            ("str", Type::Str),
            ("RID", Type::Rid),
            ("unit", Type::Unit),
            ("void", Type::Unit),
        ];
        if segs.len() == 1 {
            let name = segs[0].as_str();
            if let Some((_, ty)) = PRIMS.iter().find(|(n, _)| *n == name) {
                return ty.clone();
            }
            if let Some(ty) = self.program.module_types.get(&(mod_id, name.to_string())) {
                return ty.clone();
            }
            self.err(mod_id, "E3001", format!("unknown type `{name}`"), span);
            return Type::Error;
        }
        if segs.len() == 2
            && let Some(&target_mod) = self.module(mod_id).imports.get(&segs[0])
            && let Some(ty) = self.program.module_types.get(&(target_mod, segs[1].clone())).cloned()
        {
            self.check_type_visibility(mod_id, &ty, span);
            return ty;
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
