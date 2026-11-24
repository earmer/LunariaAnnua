use super::Parser;
use crate::ast::{AstId, AstNode};
use crate::span::Span;
use crate::token::TokenKind;

impl<'a> Parser<'a> {
    fn parse_prefix_type(&mut self, start: Span, make: fn(AstId) -> AstNode) -> AstId {
        self.advance();
        let inner = self.parse_type();
        self.alloc_merged(start, inner, make(inner))
    }

    /// Parses a `.luna` type expression (`[]T`, `[..]T`, `[K]V`, `?T`, `!T`, `weak ?T`, `fn(...) -> R`, named).
    pub fn parse_type(&mut self) -> AstId {
        let start = self.curr.span;
        match self.curr.kind {
            TokenKind::KwWeak => self.parse_prefix_type(start, |inner| AstNode::TypeWeak {
                inner,
            }),
            TokenKind::Question => self.parse_prefix_type(start, |inner| AstNode::TypeOptional {
                inner,
            }),
            TokenKind::Bang => self.parse_prefix_type(start, |inner| AstNode::TypeResult {
                inner,
            }),
            TokenKind::LBracket => {
                self.advance();
                if self.eat(TokenKind::RBracket) {
                    let elem = self.parse_type();
                    self.alloc_merged(
                        start,
                        elem,
                        AstNode::TypeSlice {
                            elem,
                        },
                    )
                } else if self.eat(TokenKind::DotDot) {
                    self.expect(TokenKind::RBracket, "E1021");
                    let elem = self.parse_type();
                    self.alloc_merged(
                        start,
                        elem,
                        AstNode::TypeDynArray {
                            elem,
                        },
                    )
                } else {
                    let key = self.parse_type();
                    self.expect(TokenKind::RBracket, "E1022");
                    let value = self.parse_type();
                    self.alloc_merged(
                        start,
                        value,
                        AstNode::TypeMap {
                            key,
                            value,
                        },
                    )
                }
            }
            TokenKind::KwFn => {
                self.advance();
                self.expect(TokenKind::LParen, "E1023");
                let params =
                    self.parse_comma_list(TokenKind::RParen, "E1024", |p| Some(p.parse_type()));
                let ret = self.parse_opt_ret_type();
                self.alloc_from(
                    start,
                    AstNode::TypeFn {
                        params,
                        ret,
                    },
                )
            }
            TokenKind::Ident(sym) => {
                self.advance();
                let path = self.parse_ident_path_tail((sym, start), "E1025");
                self.alloc_from(
                    start,
                    AstNode::TypeNamed {
                        path,
                    },
                )
            }
            _ => {
                self.error_code("E1026");
                self.arena.alloc(AstNode::Error, start)
            }
        }
    }
}
