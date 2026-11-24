use super::Parser;
use crate::ast::{AstId, AstNode, AstRange, CapabilityKind};
use crate::token::TokenKind;

impl<'a> Parser<'a> {
    pub(super) fn parse_top_level_item(&mut self) -> AstId {
        let caps = self.parse_capabilities();
        let is_pub = self.eat(TokenKind::KwPub);
        let is_inline = self.eat(TokenKind::KwInline);

        if let Some(sym) = self.is_arena_struct_start() {
            let arena_span = self.curr.span;
            self.advance(); // `arena`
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
            _ => {
                if is_pub || is_inline || !caps.is_empty() {
                    self.error_here(
                        "E1001",
                        "expected `fn`, `struct`, `ref struct`, `enum`, or `interface` after modifiers",
                    );
                    let span = self.curr.span;
                    self.synchronize();
                    return self.alloc_error(span);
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
            if let Some((sym, end_span)) =
                self.expect_ident("E1002", "expected capability name after `@`")
            {
                let kind = match self.lexer.interner().resolve(sym) {
                    "no_alloc" => CapabilityKind::NoAlloc,
                    "readonly_append" => CapabilityKind::ReadonlyAppend,
                    "transactional" => CapabilityKind::Transactional,
                    "sandbox" => CapabilityKind::Sandbox,
                    _ => CapabilityKind::Custom(sym),
                };
                let id = self.arena.alloc(
                    AstNode::Capability {
                        kind,
                    },
                    start.merge(end_span),
                );
                caps.push(id);
            }
        }
        self.arena.alloc_list(&caps)
    }

    fn parse_import(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `import`

        let (path, path_str) = if let TokenKind::StrLit(sym) = self.curr.kind {
            self.advance();
            (AstRange::EMPTY, Some(sym))
        } else {
            let range = if let Some(first) =
                self.expect_ident("E1003", "expected module path after `import`")
            {
                self.parse_ident_path_tail(
                    first,
                    "E1004",
                    "expected identifier after `.` in import path",
                )
            } else {
                AstRange::EMPTY
            };
            (range, None)
        };

        let alias = if self.eat(TokenKind::KwAs) {
            self.expect_ident("E1005", "expected alias identifier after `as`").map(|(sym, _)| sym)
        } else {
            None
        };

        self.eat(TokenKind::Semi);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Import {
                path,
                path_str,
                alias,
            },
            span,
        )
    }

    fn parse_fn_decl(&mut self, is_pub: bool, is_inline: bool, caps: AstRange) -> AstId {
        let start = self.curr.span;
        self.advance(); // `fn`

        // Optional method receiver: `fn (panel: SandboxPanel) view(dt: f32) -> !ui.SlotNode`
        let receiver = if self.curr.kind == TokenKind::LParen {
            let r_start = self.curr.span;
            self.advance(); // `(`
            let r_param = if let Some((r_name, _)) =
                self.expect_ident("E1006", "expected receiver name in method declaration")
            {
                self.expect(TokenKind::Colon, "E1007", "expected `:` after receiver name");
                let r_ty = self.parse_type();
                let r_span = r_start.merge(self.prev_span);
                Some(self.arena.alloc(
                    AstNode::Param {
                        name: r_name,
                        ty: Some(r_ty),
                        default: None,
                    },
                    r_span,
                ))
            } else {
                None
            };
            self.expect(TokenKind::RParen, "E1010", "expected `)` after method receiver");
            r_param
        } else {
            None
        };

        let Some((name, _)) = self.expect_ident("E1006", "expected function name after `fn`")
        else {
            self.synchronize();
            return self.alloc_error(start.merge(self.prev_span));
        };

        let params = self.parse_param_list();
        let ret_type = self.parse_opt_ret_type();

        self.reject_lbrace("E1007", "function body must be closed by `end`, not `{}`", false);
        let body = self.parse_block_until_end();
        let span = start.merge(self.prev_span);
        self.arena.alloc(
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
            span,
        )
    }

    pub(super) fn parse_param_list(&mut self) -> AstRange {
        if !self.expect(TokenKind::LParen, "E1008", "expected `(` for parameter list") {
            return AstRange::EMPTY;
        }
        self.parse_comma_list(TokenKind::RParen, "E1010", "expected `)` after parameters", |p| {
            let p_start = p.curr.span;
            let _is_mut = p.eat(TokenKind::KwVar);
            let (name, _) = p.expect_ident("E1009", "expected parameter name")?;
            let ty = p.parse_opt_type_ann();
            let default = p.eat(TokenKind::Eq).then(|| p.parse_expr());
            let p_span = p_start.merge(p.prev_span);
            Some(p.arena.alloc(
                AstNode::Param {
                    name,
                    ty,
                    default,
                },
                p_span,
            ))
        })
    }

    fn parse_struct_decl(&mut self, is_pub: bool, is_ref: bool, caps: AstRange) -> AstId {
        let start = self.curr.span;
        if is_ref {
            self.advance(); // `ref`
        }
        self.advance(); // `struct`

        let Some((name, _)) = self.expect_ident("E1011", "expected struct name") else {
            self.synchronize();
            return self.alloc_error(start.merge(self.prev_span));
        };

        self.reject_lbrace("E1012", "struct declaration must be closed by `end`, not `{}`", true);

        let mut fields = Vec::new();
        while !matches!(self.curr.kind, TokenKind::KwEnd | TokenKind::RBrace | TokenKind::Eof) {
            let f_start = self.curr.span;
            let f_pub = self.eat(TokenKind::KwPub);
            let Some((f_name, _)) = self.expect_ident("E1013", "expected field name") else {
                self.synchronize();
                break;
            };
            self.expect(TokenKind::Colon, "E1014", "expected `:` after field name");
            let ty = self.parse_type();
            let default = self.eat(TokenKind::Eq).then(|| self.parse_expr());
            let f_span = f_start.merge(self.prev_span);
            fields.push(self.arena.alloc(
                AstNode::FieldDecl {
                    is_pub: f_pub,
                    name: f_name,
                    ty,
                    default,
                },
                f_span,
            ));
            let _ = self.eat(TokenKind::Comma) || self.eat(TokenKind::Semi);
        }

        self.expect(TokenKind::KwEnd, "E1015", "expected `end` to close struct declaration");
        let span = start.merge(self.prev_span);
        let fields = self.arena.alloc_list(&fields);
        self.arena.alloc(
            AstNode::StructDecl {
                is_pub,
                is_ref,
                name,
                caps,
                fields,
            },
            span,
        )
    }

    fn parse_enum_decl(&mut self, is_pub: bool) -> AstId {
        let start = self.curr.span;
        self.advance(); // `enum`

        let Some((name, _)) = self.expect_ident("E1016", "expected enum name") else {
            self.synchronize();
            return self.alloc_error(start.merge(self.prev_span));
        };

        self.reject_lbrace("E1017", "enum declaration must be closed by `end`, not `{}`", true);

        let mut variants = Vec::new();
        while !matches!(self.curr.kind, TokenKind::KwEnd | TokenKind::RBrace | TokenKind::Eof) {
            let v_start = self.curr.span;
            let Some((v_name, _)) = self.expect_ident("E1018", "expected enum variant name") else {
                self.synchronize();
                break;
            };
            let payload = if self.eat(TokenKind::LParen) {
                self.parse_comma_list(
                    TokenKind::RParen,
                    "E1019",
                    "expected `)` after enum variant payload",
                    |p| Some(p.parse_type()),
                )
            } else {
                AstRange::EMPTY
            };
            let v_span = v_start.merge(self.prev_span);
            variants.push(self.arena.alloc(
                AstNode::EnumVariant {
                    name: v_name,
                    payload,
                },
                v_span,
            ));
            let _ = self.eat(TokenKind::Comma) || self.eat(TokenKind::Semi);
        }

        self.expect(TokenKind::KwEnd, "E1020", "expected `end` to close enum declaration");
        let span = start.merge(self.prev_span);
        let variants = self.arena.alloc_list(&variants);
        self.arena.alloc(
            AstNode::EnumDecl {
                is_pub,
                name,
                variants,
            },
            span,
        )
    }

    fn parse_interface_decl(&mut self, is_pub: bool) -> AstId {
        let start = self.curr.span;
        self.advance(); // `interface`

        let Some((name, _)) = self.expect_ident("E1056", "expected interface name") else {
            self.synchronize();
            return self.alloc_error(start.merge(self.prev_span));
        };

        self.reject_lbrace(
            "E1057",
            "interface declaration must be closed by `end`, not `{}`",
            true,
        );

        let mut methods = Vec::new();
        while !matches!(self.curr.kind, TokenKind::KwEnd | TokenKind::RBrace | TokenKind::Eof) {
            if self.curr.kind == TokenKind::Semi {
                self.advance();
                continue;
            }
            let m_start = self.curr.span;
            if !self.expect(TokenKind::KwFn, "E1058", "expected `fn` in interface declaration") {
                self.synchronize();
                break;
            }
            let Some((m_name, _)) = self.expect_ident("E1059", "expected method name in interface")
            else {
                self.synchronize();
                break;
            };
            let params = self.parse_param_list();
            let ret_type = self.parse_opt_ret_type();
            let m_span = m_start.merge(self.prev_span);
            methods.push(self.arena.alloc(
                AstNode::InterfaceMethod {
                    name: m_name,
                    params,
                    ret_type,
                },
                m_span,
            ));
            self.eat(TokenKind::Semi);
        }

        self.expect(TokenKind::KwEnd, "E1060", "expected `end` to close interface declaration");
        let span = start.merge(self.prev_span);
        let methods = self.arena.alloc_list(&methods);
        self.arena.alloc(
            AstNode::InterfaceDecl {
                is_pub,
                name,
                methods,
            },
            span,
        )
    }
}
