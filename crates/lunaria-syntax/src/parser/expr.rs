use super::Parser;
use crate::ast::{AstId, AstNode};
use crate::token::{TokenKind, UnaryOp};

impl<'a> Parser<'a> {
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
        let unary_op = match self.curr.kind {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Bang | TokenKind::KwNot => Some(UnaryOp::Not),
            TokenKind::Tilde => Some(UnaryOp::BitNot),
            _ => None,
        };
        if let Some(op) = unary_op {
            self.advance();
            let operand = self.parse_unary_expr(allow_trailing_do);
            let span = start.merge(self.arena.span(operand));
            return self.arena.alloc(
                AstNode::Unary {
                    op,
                    operand,
                },
                span,
            );
        }
        if self.eat(TokenKind::KwTry) {
            let expr = self.parse_unary_expr(allow_trailing_do);
            let span = start.merge(self.arena.span(expr));
            return self.arena.alloc(
                AstNode::Try {
                    expr,
                },
                span,
            );
        }
        self.parse_postfix_expr(allow_trailing_do)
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
        let args = self.parse_comma_list(
            TokenKind::RParen,
            "E1038",
            "expected `)` after call arguments",
            |p| {
                let arg_start = p.curr.span;
                let (name, value) = if let TokenKind::Ident(sym) = p.curr.kind
                    && p.peek().kind == TokenKind::Eq
                {
                    p.advance(); // ident
                    p.advance(); // `=`
                    (Some(sym), p.parse_expr())
                } else {
                    (None, p.parse_expr())
                };
                let arg_span = arg_start.merge(p.arena.span(value));
                Some(p.arena.alloc(
                    AstNode::CallArg {
                        name,
                        value,
                    },
                    arg_span,
                ))
            },
        );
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
        let fields = self.parse_comma_list(
            TokenKind::RBrace,
            "E1040",
            "expected `}` after struct literal",
            |p| {
                let f_start = p.curr.span;
                let (name, _) = p.expect_ident("E1039", "expected field name in struct literal")?;
                let value = if p.eat(TokenKind::Eq) {
                    p.parse_expr()
                } else {
                    // Shorthand `{ x, y }`
                    p.arena.alloc(AstNode::Ident(name), f_start)
                };
                let f_span = f_start.merge(p.arena.span(value));
                Some(p.arena.alloc(
                    AstNode::StructLitField {
                        name,
                        value,
                    },
                    f_span,
                ))
            },
        );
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
        if matches!(self.peek().kind, TokenKind::Ident(_)) {
            return self.parse_struct_lit(None);
        }
        self.advance(); // `{`
        let entries = self.parse_comma_list(
            TokenKind::RBrace,
            "E1042",
            "expected `}` after map literal",
            |p| {
                let e_start = p.curr.span;
                let key = p.parse_expr();
                p.expect(TokenKind::Eq, "E1041", "expected `=` between map key and value");
                let value = p.parse_expr();
                let e_span = e_start.merge(p.arena.span(value));
                Some(p.arena.alloc(
                    AstNode::MapEntry {
                        key,
                        value,
                    },
                    e_span,
                ))
            },
        );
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
                let elems = self.parse_comma_list(
                    TokenKind::RBracket,
                    "E1044",
                    "expected `]` after array literal",
                    |p| Some(p.parse_expr()),
                );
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
}
