use super::Parser;
use crate::ast::{AstId, AstNode};
use crate::token::TokenKind;

impl<'a> Parser<'a> {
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
                let params = self.parse_comma_list(
                    TokenKind::RParen,
                    "E1024",
                    "expected `)` in function type",
                    |p| Some(p.parse_type()),
                );
                let ret = self.parse_opt_ret_type();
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
                let path = self.parse_ident_path_tail(
                    (sym, first_span),
                    "E1025",
                    "expected type segment after `.`",
                );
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
}
