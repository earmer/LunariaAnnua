//! Declaration collection (Passes 1 & 2) and type-expression resolution.

use lunaria_syntax::{AstId, AstNode, AstRange, CapabilityKind, Span};

use super::{
    EnumInfo, FieldInfo, FnId, FnInfo, InterfaceInfo, ParamInfo, StructInfo, TypeChecker,
    VariantInfo,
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
    pub(super) fn collect_declarations(&mut self) {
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
                match *m.arena.get(item_id) {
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
        let name_str = m.interner.resolve(name).to_string();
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
        let name_str = m.interner.resolve(name).to_string();
        let Some(Type::Enum(id)) =
            self.program.module_types.get(&(mod_id, name_str.clone())).cloned()
        else {
            return;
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
        let name_str = m.interner.resolve(name).to_string();
        let Some(Type::Interface(id)) =
            self.program.module_types.get(&(mod_id, name_str.clone())).cloned()
        else {
            return;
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
                let pty = ty.map_or(Type::Unknown, |tid| self.resolve_type(mod_id, tid));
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
