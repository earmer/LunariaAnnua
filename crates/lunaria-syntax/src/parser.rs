use crate::ast::{AstArena, AstId, AstNode, AstRange, CapabilityKind};
use crate::diagnostic::Diagnostics;
use crate::lexer::Lexer;
use crate::span::{Interner, Span, Symbol};
use crate::token::{Token, TokenKind, UnaryOp};

/// Result of parsing a `.luna` source buffer.
#[derive(Debug)]
pub struct ParseResult {
    pub root: AstId,
    pub arena: AstArena,
    pub interner: Interner,
    pub diagnostics: Diagnostics,
}

/// Odin-style single-pass recursive-descent parser writing into a flat `AstArena`.
pub struct Parser<'a> {
    lexer: Lexer<'a>,
    curr: Token,
    peeked: Option<Token>,
    prev_span: Span,
    arena: AstArena,
    diagnostics: Diagnostics,
}

impl<'a> Parser<'a> {
    /// Creates a new parser for `source`, interning strings into `interner`.
    pub fn new(source: &'a [u8], interner: &'a mut Interner) -> Self {
        let mut lexer = Lexer::new(source, interner);
        let mut diagnostics = Diagnostics::new();
        let curr = lexer.next_token(&mut diagnostics);
        let estimated_nodes = (source.len() / 8).max(16);
        Self {
            lexer,
            curr,
            peeked: None,
            prev_span: Span::default(),
            arena: AstArena::with_capacity(estimated_nodes, estimated_nodes),
            diagnostics,
        }
    }

    /// Parses a complete `.luna` module and returns `(root, arena, diagnostics)`.
    pub fn parse_module(mut self) -> (AstId, AstArena, Diagnostics) {
        let start = self.curr.span;
        let mut items = Vec::new();
        while self.curr.kind != TokenKind::Eof {
            if self.curr.kind == TokenKind::Semi {
                self.advance();
                continue;
            }
            let before = self.curr.span;
            let item = self.parse_top_level_item();
            items.push(item);
            // Guarantee forward progress on malformed tokens.
            if self.curr.span == before && self.curr.kind != TokenKind::Eof {
                self.advance();
            }
        }
        let range = self.arena.alloc_list(&items);
        let span = start.merge(self.prev_span);
        let root = self.arena.alloc(
            AstNode::Module {
                items: range,
            },
            span,
        );
        (root, self.arena, self.diagnostics)
    }

    // -------------------------------------------------------------------------
    // Token stream helpers
    // -------------------------------------------------------------------------

    #[inline]
    fn advance(&mut self) -> Token {
        let prev = self.curr;
        self.prev_span = prev.span;
        self.curr = match self.peeked.take() {
            Some(tok) => tok,
            None => self.lexer.next_token(&mut self.diagnostics),
        };
        prev
    }

    #[inline]
    fn peek(&mut self) -> Token {
        if let Some(tok) = self.peeked {
            return tok;
        }
        let tok = self.lexer.next_token(&mut self.diagnostics);
        self.peeked = Some(tok);
        tok
    }

    #[inline]
    fn eat(&mut self, kind: TokenKind) -> bool {
        if self.curr.kind == kind {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: TokenKind, code: &str, msg: &str) -> bool {
        if self.curr.kind == kind {
            self.advance();
            true
        } else {
            self.error_here(code, msg);
            false
        }
    }

    fn expect_ident(&mut self, code: &str, msg: &str) -> Option<(Symbol, Span)> {
        if let TokenKind::Ident(sym) = self.curr.kind {
            let span = self.curr.span;
            self.advance();
            Some((sym, span))
        } else {
            self.error_here(code, msg);
            None
        }
    }

    fn error_here(&mut self, code: &str, msg: impl Into<String>) {
        self.diagnostics.error(self.lexer.source(), code, msg, self.curr.span);
    }

    fn alloc_error(&mut self, span: Span) -> AstId {
        self.arena.alloc(AstNode::Error, span)
    }

    /// Skips tokens until a likely statement or item boundary for error recovery.
    fn synchronize(&mut self) {
        while self.curr.kind != TokenKind::Eof {
            match self.curr.kind {
                TokenKind::Semi => {
                    self.advance();
                    return;
                }
                TokenKind::KwEnd
                | TokenKind::KwElse
                | TokenKind::KwElif
                | TokenKind::KwCase
                | TokenKind::KwFn
                | TokenKind::KwStruct
                | TokenKind::KwRef
                | TokenKind::KwEnum
                | TokenKind::KwInterface
                | TokenKind::KwLet
                | TokenKind::KwVar
                | TokenKind::KwConst
                | TokenKind::KwIf
                | TokenKind::KwWhile
                | TokenKind::KwFor
                | TokenKind::KwReturn
                | TokenKind::KwImport
                | TokenKind::KwPub
                | TokenKind::At => return,
                _ => {
                    self.advance();
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Top-level items & declarations
    // -------------------------------------------------------------------------

    fn parse_top_level_item(&mut self) -> AstId {
        let caps = self.parse_capabilities();
        let is_pub = self.eat(TokenKind::KwPub);
        let is_inline = self.eat(TokenKind::KwInline);

        let kind = self.curr.kind;
        match kind {
            TokenKind::KwImport => self.parse_import(),
            TokenKind::KwFn => self.parse_fn_decl(is_pub, is_inline, caps),
            TokenKind::KwRef if self.peek().kind == TokenKind::KwStruct => {
                self.parse_struct_decl(is_pub, true, caps)
            }
            TokenKind::Ident(sym)
                if self.lexer.interner().resolve(sym) == "arena"
                    && self.peek().kind == TokenKind::KwStruct =>
            {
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
                self.parse_struct_decl(is_pub, false, caps_with_arena)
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
            let mut segments = Vec::new();
            if let Some((sym, span)) =
                self.expect_ident("E1003", "expected module path after `import`")
            {
                segments.push(self.arena.alloc(AstNode::Ident(sym), span));
                while self.eat(TokenKind::Dot) {
                    if let Some((seg, seg_span)) =
                        self.expect_ident("E1004", "expected identifier after `.` in import path")
                    {
                        segments.push(self.arena.alloc(AstNode::Ident(seg), seg_span));
                    } else {
                        break;
                    }
                }
            }
            (self.arena.alloc_list(&segments), None)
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
        let ret_type = if self.eat(TokenKind::Arrow) {
            Some(self.parse_type())
        } else {
            None
        };

        if self.curr.kind == TokenKind::LBrace {
            self.error_here("E1007", "function body must be closed by `end`, not `{}`");
        }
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

    fn parse_param_list(&mut self) -> AstRange {
        let mut params = Vec::new();
        if !self.expect(TokenKind::LParen, "E1008", "expected `(` for parameter list") {
            return AstRange::EMPTY;
        }
        while self.curr.kind != TokenKind::RParen && self.curr.kind != TokenKind::Eof {
            let p_start = self.curr.span;
            let _is_mut = self.eat(TokenKind::KwVar);
            let Some((name, _)) = self.expect_ident("E1009", "expected parameter name") else {
                break;
            };
            let ty = if self.eat(TokenKind::Colon) {
                Some(self.parse_type())
            } else {
                None
            };
            let default = if self.eat(TokenKind::Eq) {
                Some(self.parse_expr())
            } else {
                None
            };
            let p_span = p_start.merge(self.prev_span);
            params.push(self.arena.alloc(
                AstNode::Param {
                    name,
                    ty,
                    default,
                },
                p_span,
            ));
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RParen, "E1010", "expected `)` after parameters");
        self.arena.alloc_list(&params)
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

        if self.curr.kind == TokenKind::LBrace {
            self.error_here("E1012", "struct declaration must be closed by `end`, not `{}`");
            self.advance();
        }

        let mut fields = Vec::new();
        while self.curr.kind != TokenKind::KwEnd
            && self.curr.kind != TokenKind::RBrace
            && self.curr.kind != TokenKind::Eof
        {
            let f_start = self.curr.span;
            let f_pub = self.eat(TokenKind::KwPub);
            let Some((f_name, _)) = self.expect_ident("E1013", "expected field name") else {
                self.synchronize();
                break;
            };
            self.expect(TokenKind::Colon, "E1014", "expected `:` after field name");
            let ty = self.parse_type();
            let default = if self.eat(TokenKind::Eq) {
                Some(self.parse_expr())
            } else {
                None
            };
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

        if self.curr.kind == TokenKind::LBrace {
            self.error_here("E1017", "enum declaration must be closed by `end`, not `{}`");
            self.advance();
        }

        let mut variants = Vec::new();
        while self.curr.kind != TokenKind::KwEnd
            && self.curr.kind != TokenKind::RBrace
            && self.curr.kind != TokenKind::Eof
        {
            let v_start = self.curr.span;
            let Some((v_name, _)) = self.expect_ident("E1018", "expected enum variant name") else {
                self.synchronize();
                break;
            };
            let mut payload = Vec::new();
            if self.eat(TokenKind::LParen) {
                while self.curr.kind != TokenKind::RParen && self.curr.kind != TokenKind::Eof {
                    payload.push(self.parse_type());
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(TokenKind::RParen, "E1019", "expected `)` after enum variant payload");
            }
            let payload_range = self.arena.alloc_list(&payload);
            let v_span = v_start.merge(self.prev_span);
            variants.push(self.arena.alloc(
                AstNode::EnumVariant {
                    name: v_name,
                    payload: payload_range,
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

        if self.curr.kind == TokenKind::LBrace {
            self.error_here("E1057", "interface declaration must be closed by `end`, not `{}`");
            self.advance();
        }

        let mut methods = Vec::new();
        while self.curr.kind != TokenKind::KwEnd
            && self.curr.kind != TokenKind::RBrace
            && self.curr.kind != TokenKind::Eof
        {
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
            let ret_type = if self.eat(TokenKind::Arrow) {
                Some(self.parse_type())
            } else {
                None
            };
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

    // -------------------------------------------------------------------------
    // Types
    // -------------------------------------------------------------------------

    /// Parses a `.luna` type expression (`[]T`, `[..]T`, `[K]V`, `?T`, `!T`, `weak ?T`, `fn(...) -> R`, named).
    pub fn parse_type(&mut self) -> AstId {
        let start = self.curr.span;
        match self.curr.kind {
            TokenKind::KwWeak => {
                self.advance();
                let inner = self.parse_type();
                let span = start.merge(self.arena.span(inner));
                self.arena.alloc(
                    AstNode::TypeWeak {
                        inner,
                    },
                    span,
                )
            }
            TokenKind::Question => {
                self.advance();
                let inner = self.parse_type();
                let span = start.merge(self.arena.span(inner));
                self.arena.alloc(
                    AstNode::TypeOptional {
                        inner,
                    },
                    span,
                )
            }
            TokenKind::Bang => {
                self.advance();
                let inner = self.parse_type();
                let span = start.merge(self.arena.span(inner));
                self.arena.alloc(
                    AstNode::TypeResult {
                        inner,
                    },
                    span,
                )
            }
            TokenKind::LBracket => {
                self.advance();
                if self.eat(TokenKind::RBracket) {
                    let elem = self.parse_type();
                    let span = start.merge(self.arena.span(elem));
                    self.arena.alloc(
                        AstNode::TypeSlice {
                            elem,
                        },
                        span,
                    )
                } else if self.eat(TokenKind::DotDot) {
                    self.expect(
                        TokenKind::RBracket,
                        "E1021",
                        "expected `]` in dynamic array type `[..]T`",
                    );
                    let elem = self.parse_type();
                    let span = start.merge(self.arena.span(elem));
                    self.arena.alloc(
                        AstNode::TypeDynArray {
                            elem,
                        },
                        span,
                    )
                } else {
                    let key = self.parse_type();
                    self.expect(
                        TokenKind::RBracket,
                        "E1022",
                        "expected `]` after map key type `[K]V`",
                    );
                    let value = self.parse_type();
                    let span = start.merge(self.arena.span(value));
                    self.arena.alloc(
                        AstNode::TypeMap {
                            key,
                            value,
                        },
                        span,
                    )
                }
            }
            TokenKind::KwFn => {
                self.advance();
                self.expect(TokenKind::LParen, "E1023", "expected `(` in function type");
                let mut params = Vec::new();
                while self.curr.kind != TokenKind::RParen && self.curr.kind != TokenKind::Eof {
                    params.push(self.parse_type());
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(TokenKind::RParen, "E1024", "expected `)` in function type");
                let ret = if self.eat(TokenKind::Arrow) {
                    Some(self.parse_type())
                } else {
                    None
                };
                let params = self.arena.alloc_list(&params);
                let span = start.merge(self.prev_span);
                self.arena.alloc(
                    AstNode::TypeFn {
                        params,
                        ret,
                    },
                    span,
                )
            }
            TokenKind::Ident(sym) => {
                let first_span = self.curr.span;
                self.advance();
                let mut segments = vec![self.arena.alloc(AstNode::Ident(sym), first_span)];
                while self.eat(TokenKind::Dot) {
                    if let Some((seg, seg_span)) =
                        self.expect_ident("E1025", "expected type segment after `.`")
                    {
                        segments.push(self.arena.alloc(AstNode::Ident(seg), seg_span));
                    } else {
                        break;
                    }
                }
                let path = self.arena.alloc_list(&segments);
                let span = start.merge(self.prev_span);
                self.arena.alloc(
                    AstNode::TypeNamed {
                        path,
                    },
                    span,
                )
            }
            _ => {
                self.error_here("E1026", "expected type");
                self.alloc_error(start)
            }
        }
    }

    // -------------------------------------------------------------------------
    // Statements & blocks
    // -------------------------------------------------------------------------

    fn parse_block_until_end(&mut self) -> AstId {
        let start = self.curr.span;
        let mut stmts = Vec::new();
        while !matches!(self.curr.kind, TokenKind::KwEnd | TokenKind::Eof) {
            if self.curr.kind == TokenKind::Semi {
                self.advance();
                continue;
            }
            let before = self.curr.span;
            stmts.push(self.parse_stmt());
            if self.curr.span == before && self.curr.kind != TokenKind::Eof {
                self.advance();
            }
        }
        self.expect(TokenKind::KwEnd, "E1027", "expected `end` to close block");
        let stmts = self.arena.alloc_list(&stmts);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Block {
                stmts,
            },
            span,
        )
    }

    fn parse_block_until_branch_end(&mut self) -> AstId {
        let start = self.curr.span;
        let mut stmts = Vec::new();
        while !matches!(
            self.curr.kind,
            TokenKind::KwEnd | TokenKind::KwElse | TokenKind::KwElif | TokenKind::Eof
        ) {
            if self.curr.kind == TokenKind::Semi {
                self.advance();
                continue;
            }
            let before = self.curr.span;
            stmts.push(self.parse_stmt());
            if self.curr.span == before && self.curr.kind != TokenKind::Eof {
                self.advance();
            }
        }
        let stmts = self.arena.alloc_list(&stmts);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Block {
                stmts,
            },
            span,
        )
    }

    fn parse_block_until_case_or_end(&mut self) -> AstId {
        let start = self.curr.span;
        let mut stmts = Vec::new();
        while !matches!(self.curr.kind, TokenKind::KwCase | TokenKind::KwEnd | TokenKind::Eof) {
            if self.curr.kind == TokenKind::Semi {
                self.advance();
                continue;
            }
            let before = self.curr.span;
            stmts.push(self.parse_stmt());
            if self.curr.span == before && self.curr.kind != TokenKind::Eof {
                self.advance();
            }
        }
        let stmts = self.arena.alloc_list(&stmts);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Block {
                stmts,
            },
            span,
        )
    }

    fn parse_stmt(&mut self) -> AstId {
        let kind = self.curr.kind;
        match kind {
            TokenKind::KwLet => self.parse_var_decl(false, false),
            TokenKind::KwVar => self.parse_var_decl(true, false),
            TokenKind::KwConst => self.parse_var_decl(false, true),
            TokenKind::KwWhile => self.parse_while_stmt(),
            TokenKind::KwFor => self.parse_for_stmt(),
            TokenKind::KwReturn => self.parse_return_stmt(),
            TokenKind::KwBreak => self.parse_break_stmt(),
            TokenKind::KwContinue => {
                let span = self.curr.span;
                self.advance();
                self.eat(TokenKind::Semi);
                self.arena.alloc(AstNode::Continue, span)
            }
            TokenKind::KwFn
            | TokenKind::KwStruct
            | TokenKind::KwEnum
            | TokenKind::KwInterface
            | TokenKind::At => self.parse_top_level_item(),
            TokenKind::KwRef if self.peek().kind == TokenKind::KwStruct => {
                self.parse_top_level_item()
            }
            TokenKind::Ident(sym)
                if self.lexer.interner().resolve(sym) == "arena"
                    && self.peek().kind == TokenKind::KwStruct =>
            {
                self.parse_top_level_item()
            }
            _ => self.parse_expr_or_assign_stmt(),
        }
    }

    fn parse_var_decl(&mut self, is_mut: bool, is_const: bool) -> AstId {
        let start = self.curr.span;
        self.advance(); // `let` / `var` / `const`

        let Some((name, _)) = self.expect_ident("E1028", "expected variable name") else {
            self.synchronize();
            return self.alloc_error(start.merge(self.prev_span));
        };

        let ty = if self.eat(TokenKind::Colon) {
            Some(self.parse_type())
        } else {
            None
        };

        let init = if self.eat(TokenKind::Eq) {
            Some(self.parse_expr())
        } else {
            None
        };

        self.eat(TokenKind::Semi);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::VarDecl {
                is_mut,
                is_const,
                name,
                ty,
                init,
            },
            span,
        )
    }

    fn parse_while_stmt(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `while`
        let cond = self.parse_binary_expr(false, 0);
        self.expect(TokenKind::KwDo, "E1029", "expected `do` after `while` condition");
        let body = self.parse_block_until_end();
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::While {
                cond,
                body,
            },
            span,
        )
    }

    fn parse_for_stmt(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `for`

        let Some((first, _)) = self.expect_ident("E1030", "expected loop variable after `for`")
        else {
            self.synchronize();
            return self.alloc_error(start.merge(self.prev_span));
        };

        let (index, binding) = if self.eat(TokenKind::Comma) {
            let Some((second, _)) = self.expect_ident("E1031", "expected value binding after `,`")
            else {
                self.synchronize();
                return self.alloc_error(start.merge(self.prev_span));
            };
            (Some(first), second)
        } else {
            (None, first)
        };

        self.expect(TokenKind::KwIn, "E1032", "expected `in` in `for` loop");
        let iter = self.parse_binary_expr(false, 0);
        self.expect(TokenKind::KwDo, "E1033", "expected `do` after `for` iterator");
        let body = self.parse_block_until_end();
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::For {
                index,
                binding,
                iter,
                body,
            },
            span,
        )
    }

    fn parse_return_stmt(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `return`
        let value = if matches!(
            self.curr.kind,
            TokenKind::Semi
                | TokenKind::KwEnd
                | TokenKind::KwElse
                | TokenKind::KwElif
                | TokenKind::KwCase
                | TokenKind::Eof
        ) {
            None
        } else {
            Some(self.parse_expr())
        };
        self.eat(TokenKind::Semi);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Return {
                value,
            },
            span,
        )
    }

    fn parse_break_stmt(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `break`
        let value = if matches!(
            self.curr.kind,
            TokenKind::Semi
                | TokenKind::KwEnd
                | TokenKind::KwElse
                | TokenKind::KwElif
                | TokenKind::KwCase
                | TokenKind::Eof
        ) {
            None
        } else {
            Some(self.parse_expr())
        };
        self.eat(TokenKind::Semi);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Break {
                value,
            },
            span,
        )
    }

    fn parse_expr_or_assign_stmt(&mut self) -> AstId {
        let start = self.curr.span;
        let expr = self.parse_expr();
        if let Some(op) = self.curr.kind.assign_op() {
            self.advance();
            let value = self.parse_expr();
            self.eat(TokenKind::Semi);
            let span = start.merge(self.prev_span);
            return self.arena.alloc(
                AstNode::Assign {
                    target: expr,
                    op,
                    value,
                },
                span,
            );
        }
        self.eat(TokenKind::Semi);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::ExprStmt {
                expr,
            },
            span,
        )
    }

    // -------------------------------------------------------------------------
    // Expressions (Odin-style single-pass precedence climbing)
    // -------------------------------------------------------------------------

    /// Parses a full expression with trailing `do ... end` blocks enabled.
    #[inline]
    pub fn parse_expr(&mut self) -> AstId {
        self.parse_binary_expr(true, 0)
    }

    /// Odin-style single-pass binary expression parser with `allow_trailing_do` disambiguation.
    pub fn parse_binary_expr(&mut self, allow_trailing_do: bool, min_prec: u8) -> AstId {
        let mut lhs = self.parse_unary_expr(allow_trailing_do);
        while let Some((op, prec)) = self.curr.kind.binary_op() {
            if prec < min_prec {
                break;
            }
            // Do not consume the closing `|` of an `if cond |val| then` payload capture.
            if self.curr.kind == TokenKind::Pipe && self.peek().kind == TokenKind::KwThen {
                break;
            }
            self.advance();
            // Left-associative: pass `prec + 1`.
            let rhs = self.parse_binary_expr(false, prec + 1);
            let span = self.arena.span(lhs).merge(self.arena.span(rhs));
            lhs = self.arena.alloc(
                AstNode::Binary {
                    op,
                    lhs,
                    rhs,
                },
                span,
            );
        }

        if min_prec == 0 && self.curr.kind == TokenKind::KwCatch {
            lhs = self.parse_catch_tail(lhs);
        }

        lhs
    }

    fn parse_catch_tail(&mut self, expr: AstId) -> AstId {
        let start = self.arena.span(expr);
        self.advance(); // `catch`
        let binding = if self.eat(TokenKind::Pipe) {
            let sym =
                self.expect_ident("E1034", "expected error binding name after `|`").map(|(s, _)| s);
            self.expect(TokenKind::Pipe, "E1035", "expected `|` after error binding");
            sym
        } else {
            None
        };
        let handler = if binding.is_none()
            && self.curr.kind != TokenKind::KwDo
            && self.curr.kind != TokenKind::LBrace
        {
            self.parse_binary_expr(true, 0)
        } else {
            self.expect(TokenKind::KwDo, "E1061", "expected `do` after `catch` (not `{}`)");
            self.parse_block_until_end()
        };
        let span = start.merge(self.arena.span(handler));
        self.arena.alloc(
            AstNode::Catch {
                expr,
                binding,
                handler,
            },
            span,
        )
    }

    fn parse_unary_expr(&mut self, allow_trailing_do: bool) -> AstId {
        let start = self.curr.span;
        match self.curr.kind {
            TokenKind::Minus => {
                self.advance();
                let operand = self.parse_unary_expr(allow_trailing_do);
                let span = start.merge(self.arena.span(operand));
                self.arena.alloc(
                    AstNode::Unary {
                        op: UnaryOp::Neg,
                        operand,
                    },
                    span,
                )
            }
            TokenKind::Bang | TokenKind::KwNot => {
                self.advance();
                let operand = self.parse_unary_expr(allow_trailing_do);
                let span = start.merge(self.arena.span(operand));
                self.arena.alloc(
                    AstNode::Unary {
                        op: UnaryOp::Not,
                        operand,
                    },
                    span,
                )
            }
            TokenKind::Tilde => {
                self.advance();
                let operand = self.parse_unary_expr(allow_trailing_do);
                let span = start.merge(self.arena.span(operand));
                self.arena.alloc(
                    AstNode::Unary {
                        op: UnaryOp::BitNot,
                        operand,
                    },
                    span,
                )
            }
            TokenKind::KwTry => {
                self.advance();
                let expr = self.parse_unary_expr(allow_trailing_do);
                let span = start.merge(self.arena.span(expr));
                self.arena.alloc(
                    AstNode::Try {
                        expr,
                    },
                    span,
                )
            }
            _ => self.parse_postfix_expr(allow_trailing_do),
        }
    }

    fn parse_postfix_expr(&mut self, allow_trailing_do: bool) -> AstId {
        let mut lhs = self.parse_primary_expr();
        loop {
            match self.curr.kind {
                TokenKind::LParen => {
                    lhs = self.parse_call_expr(lhs);
                }
                TokenKind::Dot => {
                    self.advance();
                    if let Some((field, f_span)) =
                        self.expect_ident("E1036", "expected field or method name after `.`")
                    {
                        let span = self.arena.span(lhs).merge(f_span);
                        lhs = self.arena.alloc(
                            AstNode::FieldAccess {
                                object: lhs,
                                field,
                            },
                            span,
                        );
                    } else {
                        break;
                    }
                }
                TokenKind::LBracket => {
                    self.advance();
                    let index = if self.eat(TokenKind::DotDot) {
                        self.arena.alloc(AstNode::FullRange, self.prev_span)
                    } else {
                        self.parse_expr()
                    };
                    self.expect(
                        TokenKind::RBracket,
                        "E1037",
                        "expected `]` after index expression",
                    );
                    let span = self.arena.span(lhs).merge(self.prev_span);
                    lhs = self.arena.alloc(
                        AstNode::Index {
                            object: lhs,
                            index,
                        },
                        span,
                    );
                }
                TokenKind::KwAs => {
                    self.advance();
                    let ty = self.parse_type();
                    let span = self.arena.span(lhs).merge(self.arena.span(ty));
                    lhs = self.arena.alloc(
                        AstNode::Cast {
                            expr: lhs,
                            ty,
                        },
                        span,
                    );
                }
                TokenKind::LBrace => {
                    lhs = self.parse_struct_lit(Some(lhs));
                }
                TokenKind::KwDo if allow_trailing_do => {
                    self.advance(); // `do`
                    let block = self.parse_block_until_end();
                    let span = self.arena.span(lhs).merge(self.arena.span(block));
                    lhs = self.arena.alloc(
                        AstNode::TrailingBlock {
                            expr: lhs,
                            block,
                        },
                        span,
                    );
                }
                _ => break,
            }
        }
        lhs
    }

    fn parse_call_expr(&mut self, callee: AstId) -> AstId {
        let start = self.arena.span(callee);
        self.advance(); // `(`
        let mut args = Vec::new();
        while self.curr.kind != TokenKind::RParen && self.curr.kind != TokenKind::Eof {
            let arg_start = self.curr.span;
            let (name, value) = if let TokenKind::Ident(sym) = self.curr.kind
                && self.peek().kind == TokenKind::Eq
            {
                self.advance(); // ident
                self.advance(); // `=`
                (Some(sym), self.parse_expr())
            } else {
                (None, self.parse_expr())
            };
            let arg_span = arg_start.merge(self.arena.span(value));
            args.push(self.arena.alloc(
                AstNode::CallArg {
                    name,
                    value,
                },
                arg_span,
            ));
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RParen, "E1038", "expected `)` after call arguments");
        let args = self.arena.alloc_list(&args);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Call {
                callee,
                args,
                trailing_block: None,
            },
            span,
        )
    }

    fn parse_struct_lit(&mut self, ty: Option<AstId>) -> AstId {
        let start = ty.map_or(self.curr.span, |id| self.arena.span(id));
        self.advance(); // `{`
        let mut fields = Vec::new();
        while self.curr.kind != TokenKind::RBrace && self.curr.kind != TokenKind::Eof {
            let f_start = self.curr.span;
            let Some((name, _)) =
                self.expect_ident("E1039", "expected field name in struct literal")
            else {
                break;
            };
            let value = if self.eat(TokenKind::Eq) {
                self.parse_expr()
            } else {
                // Shorthand `{ x, y }`
                self.arena.alloc(AstNode::Ident(name), f_start)
            };
            let f_span = f_start.merge(self.arena.span(value));
            fields.push(self.arena.alloc(
                AstNode::StructLitField {
                    name,
                    value,
                },
                f_span,
            ));
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RBrace, "E1040", "expected `}` after struct literal");
        let fields = self.arena.alloc_list(&fields);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::StructLit {
                ty,
                fields,
            },
            span,
        )
    }

    fn parse_brace_lit(&mut self) -> AstId {
        let start = self.curr.span;
        // Lookahead: `{ ident = ... }` or `{ ident, ... }` is an anonymous struct literal;
        // otherwise map literal `{ key = value, ... }`.
        let is_struct = matches!(self.peek().kind, TokenKind::Ident(_));
        if is_struct {
            return self.parse_struct_lit(None);
        }
        self.advance(); // `{`
        let mut entries = Vec::new();
        while self.curr.kind != TokenKind::RBrace && self.curr.kind != TokenKind::Eof {
            let e_start = self.curr.span;
            let key = self.parse_expr();
            self.expect(TokenKind::Eq, "E1041", "expected `=` between map key and value");
            let value = self.parse_expr();
            let e_span = e_start.merge(self.arena.span(value));
            entries.push(self.arena.alloc(
                AstNode::MapEntry {
                    key,
                    value,
                },
                e_span,
            ));
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RBrace, "E1042", "expected `}` after map literal");
        let entries = self.arena.alloc_list(&entries);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::MapLit {
                entries,
            },
            span,
        )
    }

    fn parse_primary_expr(&mut self) -> AstId {
        let tok = self.curr;
        match tok.kind {
            TokenKind::IntLit(v) => {
                self.advance();
                self.arena.alloc(AstNode::IntLit(v), tok.span)
            }
            TokenKind::FloatLit(v) => {
                self.advance();
                self.arena.alloc(AstNode::FloatLit(v), tok.span)
            }
            TokenKind::StrLit(s) => {
                self.advance();
                self.arena.alloc(AstNode::StrLit(s), tok.span)
            }
            TokenKind::KwTrue => {
                self.advance();
                self.arena.alloc(AstNode::BoolLit(true), tok.span)
            }
            TokenKind::KwFalse => {
                self.advance();
                self.arena.alloc(AstNode::BoolLit(false), tok.span)
            }
            TokenKind::KwNil => {
                self.advance();
                self.arena.alloc(AstNode::NilLit, tok.span)
            }
            TokenKind::Ident(sym) => {
                self.advance();
                self.arena.alloc(AstNode::Ident(sym), tok.span)
            }
            TokenKind::KwWeak => {
                self.advance();
                let sym = self.lexer.interner_mut().intern("weak");
                self.arena.alloc(AstNode::Ident(sym), tok.span)
            }
            TokenKind::Dot => {
                self.advance();
                if let Some((name, end_span)) =
                    self.expect_ident("E1062", "expected enum variant name after `.`")
                {
                    let span = tok.span.merge(end_span);
                    self.arena.alloc(
                        AstNode::EnumShorthand {
                            name,
                        },
                        span,
                    )
                } else {
                    self.alloc_error(tok.span)
                }
            }
            TokenKind::LParen => {
                self.advance();
                let expr = self.parse_expr();
                self.expect(TokenKind::RParen, "E1043", "expected `)` after expression");
                expr
            }
            TokenKind::LBracket => {
                let start = tok.span;
                self.advance();
                let mut elems = Vec::new();
                while self.curr.kind != TokenKind::RBracket && self.curr.kind != TokenKind::Eof {
                    elems.push(self.parse_expr());
                    if !self.eat(TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(TokenKind::RBracket, "E1044", "expected `]` after array literal");
                let elems = self.arena.alloc_list(&elems);
                let span = start.merge(self.prev_span);
                self.arena.alloc(
                    AstNode::ArrayLit {
                        elems,
                    },
                    span,
                )
            }
            TokenKind::LBrace => self.parse_brace_lit(),
            TokenKind::KwIf => self.parse_if_expr(),
            TokenKind::KwMatch => self.parse_match_expr(),
            TokenKind::KwFn => self.parse_fn_closure(),
            TokenKind::Pipe | TokenKind::PipePipe => self.parse_pipe_closure(),
            _ => {
                self.error_here("E1045", "expected expression");
                self.advance();
                self.alloc_error(tok.span)
            }
        }
    }

    fn parse_if_expr(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `if`
        self.parse_if_tail(start)
    }

    fn parse_if_tail(&mut self, start: Span) -> AstId {
        let mut cond = self.parse_binary_expr(false, 0);
        // Optional payload capture: `if weak_ref |val| then`
        let capture = if self.curr.kind == TokenKind::Pipe {
            self.advance(); // closing `|`
            if let AstNode::Binary {
                op: crate::token::BinOp::BitOr,
                lhs,
                rhs,
            } = *self.arena.get(cond)
                && let AstNode::Ident(sym) = *self.arena.get(rhs)
            {
                cond = lhs;
                Some(sym)
            } else {
                self.error_here("E1046", "expected capture identifier in `|ident|`");
                None
            }
        } else {
            None
        };

        self.expect(TokenKind::KwThen, "E1048", "expected `then` after `if` condition");
        let then_branch = self.parse_block_until_branch_end();

        let else_branch = if self.curr.kind == TokenKind::KwElif {
            let elif_start = self.curr.span;
            self.advance();
            Some(self.parse_if_tail(elif_start))
        } else if self.eat(TokenKind::KwElse) {
            if self.curr.kind == TokenKind::KwIf {
                let elif_start = self.curr.span;
                self.advance();
                Some(self.parse_if_tail(elif_start))
            } else {
                Some(self.parse_block_until_end())
            }
        } else {
            self.expect(TokenKind::KwEnd, "E1049", "expected `end` to close `if`");
            None
        };

        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::If {
                cond,
                capture,
                then_branch,
                else_branch,
            },
            span,
        )
    }

    fn parse_match_expr(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `match`
        let scrutinee = self.parse_binary_expr(false, 0);

        if self.curr.kind == TokenKind::LBrace {
            self.error_here("E1050", "`match` must be closed by `end`, not `{}`");
            self.advance();
        }

        let mut arms = Vec::new();
        while !matches!(self.curr.kind, TokenKind::KwEnd | TokenKind::RBrace | TokenKind::Eof) {
            let arm_start = self.curr.span;
            if !self.expect(TokenKind::KwCase, "E1050", "expected `case` in `match` expression") {
                self.synchronize();
                break;
            }
            let pattern = self.parse_binary_expr(false, 0);
            let guard = if self.eat(TokenKind::KwIf) {
                Some(self.parse_binary_expr(false, 0))
            } else {
                None
            };
            self.expect(TokenKind::FatArrow, "E1051", "expected `=>` in `match` arm");
            let body = self.parse_block_until_case_or_end();
            let arm_span = arm_start.merge(self.arena.span(body));
            arms.push(self.arena.alloc(
                AstNode::MatchArm {
                    pattern,
                    guard,
                    body,
                },
                arm_span,
            ));
        }

        self.expect(TokenKind::KwEnd, "E1052", "expected `end` to close `match`");
        let arms = self.arena.alloc_list(&arms);
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Match {
                scrutinee,
                arms,
            },
            span,
        )
    }

    fn parse_fn_closure(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `fn`
        let params = self.parse_param_list();
        let ret_type = if self.eat(TokenKind::Arrow) {
            Some(self.parse_type())
        } else {
            None
        };
        if self.curr.kind == TokenKind::LBrace {
            self.error_here("E1053", "closure body must be closed by `end`, not `{}`");
        }
        let body = self.parse_block_until_end();
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Closure {
                params,
                ret_type,
                body,
            },
            span,
        )
    }

    fn parse_pipe_closure(&mut self) -> AstId {
        let start = self.curr.span;
        let mut params = Vec::new();
        if self.eat(TokenKind::PipePipe) {
            // Zero-parameter closure `|| expr`
        } else {
            self.advance(); // `|`
            while self.curr.kind != TokenKind::Pipe && self.curr.kind != TokenKind::Eof {
                let p_start = self.curr.span;
                let Some((name, _)) = self.expect_ident("E1054", "expected closure parameter name")
                else {
                    break;
                };
                let ty = if self.eat(TokenKind::Colon) {
                    Some(self.parse_type())
                } else {
                    None
                };
                let p_span = p_start.merge(self.prev_span);
                params.push(self.arena.alloc(
                    AstNode::Param {
                        name,
                        ty,
                        default: None,
                    },
                    p_span,
                ));
                if !self.eat(TokenKind::Comma) {
                    break;
                }
            }
            self.expect(TokenKind::Pipe, "E1055", "expected `|` after closure parameters");
        }
        let ret_type = if self.eat(TokenKind::Arrow) {
            Some(self.parse_type())
        } else {
            None
        };
        let body = if self.eat(TokenKind::KwDo) {
            self.parse_block_until_end()
        } else {
            self.parse_expr()
        };
        let params = self.arena.alloc_list(&params);
        let span = start.merge(self.arena.span(body));
        self.arena.alloc(
            AstNode::Closure {
                params,
                ret_type,
                body,
            },
            span,
        )
    }
}
