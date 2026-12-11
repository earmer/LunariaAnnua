use super::Parser;
use crate::ast::{AstId, AstNode, AstRange, CapabilityKind};
use crate::span::{Span, Symbol};
use crate::token::TokenKind;

const CAPABILITIES: &[(&str, CapabilityKind)] = &[
    ("no_alloc", CapabilityKind::NoAlloc),
    ("readonly_append", CapabilityKind::ReadonlyAppend),
    ("transactional", CapabilityKind::Transactional),
    ("sandbox", CapabilityKind::Sandbox),
    ("host", CapabilityKind::Host),
];

impl<'a> Parser<'a> {
    pub(super) fn parse_top_level_item(&mut self) -> AstId {
        let caps = self.parse_capabilities();
        let is_pub = self.eat(TokenKind::KwPub);
        let is_inline = self.eat(TokenKind::KwInline);

        if let Some(sym) = self.is_arena_struct_start() {
            let arena_span = self.curr.span;
            self.advance();
            let cap_id = self.arena.alloc(
                AstNode::Capability {
                    kind: CapabilityKind::Custom(sym),
                },
                arena_span,
            );
            let mut cap_vec: Vec<AstId> = self.arena.slice(caps).to_vec();
            cap_vec.push(cap_id);
            let caps_with_arena = self.arena.alloc_list(&cap_vec);
            return self.parse_struct_decl(is_pub, false, caps_with_arena);
        }

        let kind = self.curr.kind;
        match kind {
            TokenKind::KwImport => self.parse_import(),
            TokenKind::KwFn => self.parse_fn_decl(is_pub, is_inline, caps),
            TokenKind::KwRef if self.peek().kind == TokenKind::KwStruct => {
                self.parse_struct_decl(is_pub, true, caps)
            }
            TokenKind::KwStruct => self.parse_struct_decl(is_pub, false, caps),
            TokenKind::KwEnum => self.parse_enum_decl(is_pub),
            TokenKind::KwInterface => self.parse_interface_decl(is_pub),
            TokenKind::KwConst => self.parse_const_decl(is_pub),
            _ => {
                if is_pub || is_inline || !caps.is_empty() {
                    let span = self.curr.span;
                    self.error_code("E1001");
                    self.synchronize();
                    return self.arena.alloc(AstNode::Error, span);
                }
                self.parse_stmt()
            }
        }
    }

    fn parse_capabilities(&mut self) -> AstRange {
        let mut caps = Vec::new();
        while self.curr.kind == TokenKind::At {
            let start = self.curr.span;
            self.advance();
            if let Some((sym, _)) = self.expect_ident("E1002") {
                let name = self.lexer.interner().resolve(sym);
                let kind = CAPABILITIES
                    .iter()
                    .find(|&&(k, _)| k == name)
                    .map_or(CapabilityKind::Custom(sym), |&(_, v)| v);
                caps.push(self.alloc_from(
                    start,
                    AstNode::Capability {
                        kind,
                    },
                ));
            }
        }
        self.arena.alloc_list(&caps)
    }

    fn parse_import(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance();
        let (path, path_str) = if let TokenKind::StrLit(sym) = self.curr.kind {
            self.advance();
            (AstRange::EMPTY, Some(sym))
        } else {
            let range = self
                .expect_ident("E1003")
                .map_or(AstRange::EMPTY, |first| self.parse_ident_path_tail(first, "E1004"));
            (range, None)
        };
        let alias = if self.eat(TokenKind::KwAs) {
            self.expect_ident("E1005").map(|(sym, _)| sym)
        } else {
            None
        };
        self.eat(TokenKind::Semi);
        self.alloc_from(
            start,
            AstNode::Import {
                path,
                path_str,
                alias,
            },
        )
    }

    fn parse_fn_decl(&mut self, is_pub: bool, is_inline: bool, caps: AstRange) -> AstId {
        let start = self.curr.span;
        self.advance();
        let receiver = if self.curr.kind == TokenKind::LParen {
            let r_start = self.curr.span;
            self.advance();
            let r_param = self.expect_ident("E1006").map(|(r_name, _)| {
                self.expect(TokenKind::Colon, "E1007");
                let r_ty = self.parse_type();
                self.alloc_from(
                    r_start,
                    AstNode::Param {
                        name: r_name,
                        ty: Some(r_ty),
                        default: None,
                    },
                )
            });
            self.expect(TokenKind::RParen, "E1010");
            r_param
        } else {
            None
        };

        let name = match self.expect_ident_or_sync(start, "E1006") {
            Ok(n) => n,
            Err(e) => return e,
        };
        let params = self.parse_param_list();
        let ret_type = self.parse_opt_ret_type();
        self.reject_lbrace("E1007", false);
        let body = self.parse_block_until_end();
        self.alloc_from(
            start,
            AstNode::FnDecl {
                is_pub,
                is_inline,
                receiver,
                name,
                caps,
                params,
                ret_type,
                body,
            },
        )
    }

    pub(super) fn parse_param_list(&mut self) -> AstRange {
        if !self.expect(TokenKind::LParen, "E1008") {
            return AstRange::EMPTY;
        }
        self.parse_comma_list(TokenKind::RParen, "E1010", |p| {
            let p_start = p.curr.span;
            let _is_mut = p.eat(TokenKind::KwVar);
            let (name, _) = p.expect_ident("E1009")?;
            let ty = p.parse_opt_type_ann();
            let default = p.eat(TokenKind::Eq).then(|| p.parse_expr());
            Some(p.alloc_from(
                p_start,
                AstNode::Param {
                    name,
                    ty,
                    default,
                },
            ))
        })
    }

    fn parse_named_end_decl(
        &mut self,
        start: Span,
        name_code: &str,
        brace_code: &str,
        end_code: &str,
        parse_item: impl FnMut(&mut Self) -> Option<AstId>,
    ) -> Result<(Symbol, AstRange), AstId> {
        let name = self.expect_ident_or_sync(start, name_code)?;
        self.reject_lbrace(brace_code, true);
        let items = self.parse_end_block_items(parse_item);
        self.expect(TokenKind::KwEnd, end_code);
        Ok((name, items))
    }

    fn parse_struct_decl(&mut self, is_pub: bool, is_ref: bool, caps: AstRange) -> AstId {
        let start = self.curr.span;
        if is_ref {
            self.advance();
        }
        self.advance();
        let (name, fields) =
            match self.parse_named_end_decl(start, "E1011", "E1012", "E1015", |p| {
                let f_start = p.curr.span;
                let f_pub = p.eat(TokenKind::KwPub);
                let (f_name, _) = p.expect_ident("E1013")?;
                p.expect(TokenKind::Colon, "E1014");
                let ty = p.parse_type();
                let default = p.eat(TokenKind::Eq).then(|| p.parse_expr());
                let node = p.alloc_from(
                    f_start,
                    AstNode::FieldDecl {
                        is_pub: f_pub,
                        name: f_name,
                        ty,
                        default,
                    },
                );
                let _ = p.eat(TokenKind::Comma) || p.eat(TokenKind::Semi);
                Some(node)
            }) {
                Ok(v) => v,
                Err(e) => return e,
            };
        self.alloc_from(
            start,
            AstNode::StructDecl {
                is_pub,
                is_ref,
                name,
                caps,
                fields,
            },
        )
    }

    fn parse_enum_decl(&mut self, is_pub: bool) -> AstId {
        let start = self.curr.span;
        self.advance();
        let (name, variants) =
            match self.parse_named_end_decl(start, "E1016", "E1017", "E1020", |p| {
                let v_start = p.curr.span;
                let (v_name, _) = p.expect_ident("E1018")?;
                let payload = if p.eat(TokenKind::LParen) {
                    p.parse_comma_list(TokenKind::RParen, "E1019", |p| Some(p.parse_type()))
                } else {
                    AstRange::EMPTY
                };
                let node = p.alloc_from(
                    v_start,
                    AstNode::EnumVariant {
                        name: v_name,
                        payload,
                    },
                );
                let _ = p.eat(TokenKind::Comma) || p.eat(TokenKind::Semi);
                Some(node)
            }) {
                Ok(v) => v,
                Err(e) => return e,
            };
        self.alloc_from(
            start,
            AstNode::EnumDecl {
                is_pub,
                name,
                variants,
            },
        )
    }

    fn parse_interface_decl(&mut self, is_pub: bool) -> AstId {
        let start = self.curr.span;
        self.advance();
        let (name, methods) =
            match self.parse_named_end_decl(start, "E1056", "E1057", "E1060", |p| {
                let m_start = p.curr.span;
                if !p.expect(TokenKind::KwFn, "E1058") {
                    return None;
                }
                let (m_name, _) = p.expect_ident("E1059")?;
                let params = p.parse_param_list();
                let ret_type = p.parse_opt_ret_type();
                let node = p.alloc_from(
                    m_start,
                    AstNode::InterfaceMethod {
                        name: m_name,
                        params,
                        ret_type,
                    },
                );
                p.eat(TokenKind::Semi);
                Some(node)
            }) {
                Ok(v) => v,
                Err(e) => return e,
            };
        self.alloc_from(
            start,
            AstNode::InterfaceDecl {
                is_pub,
                name,
                methods,
            },
        )
    }

    fn parse_const_decl(&mut self, is_pub: bool) -> AstId {
        let start = self.curr.span;
        self.advance(); // consume `const`
        let Some((name, _)) = self.expect_ident("E1025") else {
            return self.arena.alloc(AstNode::Error, start);
        };
        let ty = self.eat(TokenKind::Colon).then(|| self.parse_type());
        let init = self.eat(TokenKind::Eq).then(|| self.parse_expr());
        self.alloc_from(
            start,
            AstNode::ConstDecl {
                is_pub,
                name,
                ty,
                init,
            },
        )
    }
}
