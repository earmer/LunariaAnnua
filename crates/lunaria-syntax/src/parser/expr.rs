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
        self.depth += 1;
        if self.depth > super::MAX_RECURSION_DEPTH {
            let start = self.curr.span;
            self.error_code("E1063");
            self.depth -= 1;
            return self.alloc_from(start, AstNode::Error);
        }
        let mut lhs = self.parse_unary_expr(allow_trailing_do);
        while let Some((op, prec)) = self.curr.kind.binary_op() {
            if prec < min_prec
                || (self.curr.kind == TokenKind::Pipe && self.peek().kind == TokenKind::KwThen)
            {
                break;
            }
            self.advance();
            let rhs = self.parse_binary_expr(false, prec + 1);
            lhs = self.alloc_merged(
                self.arena.span(lhs),
                rhs,
                AstNode::Binary {
                    op,
                    lhs,
                    rhs,
                },
            );
        }
        if min_prec == 0 && self.curr.kind == TokenKind::KwCatch {
            lhs = self.parse_catch_tail(lhs);
        }
        self.depth -= 1;
        lhs
    }

    fn parse_catch_tail(&mut self, expr: AstId) -> AstId {
        let start = self.arena.span(expr);
        self.advance();
        let binding = if self.eat(TokenKind::Pipe) {
            let sym = self.expect_ident("E1034").map(|(s, _)| s);
            self.expect(TokenKind::Pipe, "E1035");
            sym
        } else {
            None
        };
        let handler = if binding.is_none()
            && !matches!(self.curr.kind, TokenKind::KwDo | TokenKind::LBrace)
        {
            self.parse_binary_expr(true, 0)
        } else {
            self.expect(TokenKind::KwDo, "E1061");
            self.parse_block_until_end()
        };
        self.alloc_merged(
            start,
            handler,
            AstNode::Catch {
                expr,
                binding,
                handler,
            },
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
            return self.alloc_merged(
                start,
                operand,
                AstNode::Unary {
                    op,
                    operand,
                },
            );
        }
        if self.eat(TokenKind::KwTry) {
            let expr = self.parse_unary_expr(allow_trailing_do);
            return self.alloc_merged(
                start,
                expr,
                AstNode::Try {
                    expr,
                },
            );
        }
        self.parse_postfix_expr(allow_trailing_do)
    }

    fn parse_postfix_expr(&mut self, allow_trailing_do: bool) -> AstId {
        let mut lhs = self.parse_primary_expr();
        loop {
            let lhs_span = self.arena.span(lhs);
            match self.curr.kind {
                TokenKind::LParen => lhs = self.parse_call_expr(lhs),
                TokenKind::Dot => {
                    self.advance();
                    let Some((field, _)) = self.expect_ident("E1036") else {
                        break;
                    };
                    lhs = self.alloc_from(
                        lhs_span,
                        AstNode::FieldAccess {
                            object: lhs,
                            field,
                        },
                    );
                }
                TokenKind::LBracket => {
                    self.advance();
                    let index = if self.eat(TokenKind::DotDot) {
                        self.arena.alloc(AstNode::FullRange, self.prev_span)
                    } else {
                        self.parse_expr()
                    };
                    self.expect(TokenKind::RBracket, "E1037");
                    lhs = self.alloc_from(
                        lhs_span,
                        AstNode::Index {
                            object: lhs,
                            index,
                        },
                    );
                }
                TokenKind::KwAs => {
                    self.advance();
                    let ty = self.parse_type();
                    lhs = self.alloc_merged(
                        lhs_span,
                        ty,
                        AstNode::Cast {
                            expr: lhs,
                            ty,
                        },
                    );
                }
                TokenKind::LBrace => lhs = self.parse_struct_lit(Some(lhs)),
                TokenKind::KwDo if allow_trailing_do => {
                    self.advance();
                    let block = self.parse_block_until_end();
                    lhs = self.alloc_merged(
                        lhs_span,
                        block,
                        AstNode::TrailingBlock {
                            expr: lhs,
                            block,
                        },
                    );
                }
                _ => break,
            }
        }
        lhs
    }

    fn parse_call_expr(&mut self, callee: AstId) -> AstId {
        let start = self.arena.span(callee);
        self.advance();
        let args = self.parse_comma_list(TokenKind::RParen, "E1038", |p| {
            let arg_start = p.curr.span;
            let name = if let TokenKind::Ident(sym) = p.curr.kind
                && p.peek().kind == TokenKind::Eq
            {
                p.advance();
                p.advance();
                Some(sym)
            } else {
                None
            };
            let value = p.parse_expr();
            Some(p.alloc_merged(
                arg_start,
                value,
                AstNode::CallArg {
                    name,
                    value,
                },
            ))
        });
        self.alloc_from(
            start,
            AstNode::Call {
                callee,
                args,
                trailing_block: None,
            },
        )
    }

    fn parse_struct_lit(&mut self, ty: Option<AstId>) -> AstId {
        let start = ty.map_or(self.curr.span, |id| self.arena.span(id));
        self.advance();
        let fields = self.parse_comma_list(TokenKind::RBrace, "E1040", |p| {
            let f_start = p.curr.span;
            let (name, _) = p.expect_ident("E1039")?;
            let value = if p.eat(TokenKind::Eq) {
                p.parse_expr()
            } else {
                p.arena.alloc(AstNode::Ident(name), f_start)
            };
            Some(p.alloc_merged(
                f_start,
                value,
                AstNode::StructLitField {
                    name,
                    value,
                },
            ))
        });
        self.alloc_from(
            start,
            AstNode::StructLit {
                ty,
                fields,
            },
        )
    }

    fn parse_brace_lit(&mut self) -> AstId {
        let start = self.curr.span;
        if matches!(self.peek().kind, TokenKind::Ident(_)) {
            return self.parse_struct_lit(None);
        }
        self.advance();
        let entries = self.parse_comma_list(TokenKind::RBrace, "E1042", |p| {
            let e_start = p.curr.span;
            let key = p.parse_expr();
            p.expect(TokenKind::Eq, "E1041");
            let value = p.parse_expr();
            Some(p.alloc_merged(
                e_start,
                value,
                AstNode::MapEntry {
                    key,
                    value,
                },
            ))
        });
        self.alloc_from(
            start,
            AstNode::MapLit {
                entries,
            },
        )
    }

    fn parse_primary_expr(&mut self) -> AstId {
        let tok = self.curr;
        let simple = match tok.kind {
            TokenKind::IntLit(v) => Some(AstNode::IntLit(v)),
            TokenKind::FloatLit(v) => Some(AstNode::FloatLit(v)),
            TokenKind::StrLit(s) => Some(AstNode::StrLit(s)),
            TokenKind::KwTrue => Some(AstNode::BoolLit(true)),
            TokenKind::KwFalse => Some(AstNode::BoolLit(false)),
            TokenKind::KwNil => Some(AstNode::NilLit),
            TokenKind::Ident(sym) => Some(AstNode::Ident(sym)),
            _ => None,
        };
        if let Some(node) = simple {
            self.advance();
            return self.arena.alloc(node, tok.span);
        }
        match tok.kind {
            TokenKind::KwWeak => {
                self.advance();
                let sym = self.lexer.interner_mut().intern("weak");
                self.arena.alloc(AstNode::Ident(sym), tok.span)
            }
            TokenKind::Dot => {
                self.advance();
                if let Some((name, _)) = self.expect_ident("E1062") {
                    self.alloc_from(
                        tok.span,
                        AstNode::EnumShorthand {
                            name,
                        },
                    )
                } else {
                    self.arena.alloc(AstNode::Error, tok.span)
                }
            }
            TokenKind::LParen => {
                self.advance();
                let expr = self.parse_expr();
                self.expect(TokenKind::RParen, "E1043");
                expr
            }
            TokenKind::LBracket => {
                self.advance();
                let elems =
                    self.parse_comma_list(TokenKind::RBracket, "E1044", |p| Some(p.parse_expr()));
                self.alloc_from(
                    tok.span,
                    AstNode::ArrayLit {
                        elems,
                    },
                )
            }
            TokenKind::LBrace => self.parse_brace_lit(),
            TokenKind::KwIf => self.parse_if_expr(),
            TokenKind::KwMatch => self.parse_match_expr(),
            TokenKind::KwFn => self.parse_fn_closure(),
            TokenKind::Pipe | TokenKind::PipePipe => self.parse_pipe_closure(),
            _ => {
                self.error_code("E1045");
                self.advance();
                self.arena.alloc(AstNode::Error, tok.span)
            }
        }
    }
}
