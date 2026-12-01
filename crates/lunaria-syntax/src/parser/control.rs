use super::Parser;
use crate::ast::{AstId, AstNode, AstRange};
use crate::span::Span;
use crate::token::{BinOp, TokenKind};

impl<'a> Parser<'a> {
    pub(super) fn parse_if_expr(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance();
        self.parse_if_tail(start)
    }

    fn parse_if_tail(&mut self, start: Span) -> AstId {
        let mut cond = self.parse_binary_expr(false, 0);
        let capture = if self.eat(TokenKind::Pipe) {
            if let AstNode::Binary {
                op: BinOp::BitOr,
                lhs,
                rhs,
            } = *self.arena.get(cond)
                && let AstNode::Ident(sym) = *self.arena.get(rhs)
            {
                cond = lhs;
                Some(sym)
            } else {
                self.error_code("E1046");
                None
            }
        } else {
            None
        };

        self.expect(TokenKind::KwThen, "E1048");
        let then_branch = self.parse_block(false, |k| {
            matches!(k, TokenKind::KwEnd | TokenKind::KwElse | TokenKind::KwElif)
        });

        let else_branch = if self.curr.kind == TokenKind::KwElif {
            let elif_start = self.curr.span;
            self.advance();
            Some(self.parse_if_tail(elif_start))
        } else if self.eat(TokenKind::KwElse) {
            // Same-line `else if` is not a chaining form: `elseif` is. Report it at the
            // `if` token, then recover as an `elseif` chain so the rest still parses.
            if self.curr.kind == TokenKind::KwIf && !self.curr.newline_before {
                self.error_code("E1068");
                let elif_start = self.curr.span;
                self.advance();
                Some(self.parse_if_tail(elif_start))
            } else {
                Some(self.parse_block_until_end())
            }
        } else {
            self.expect(TokenKind::KwEnd, "E1049");
            None
        };

        self.alloc_from(
            start,
            AstNode::If {
                cond,
                capture,
                then_branch,
                else_branch,
            },
        )
    }

    pub(super) fn parse_match_expr(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance();
        let scrutinee = self.parse_binary_expr(false, 0);
        self.reject_lbrace("E1050", true);

        let arms = self.parse_end_block_items(|p| {
            let arm_start = p.curr.span;
            if !p.expect(TokenKind::KwCase, "E1050") {
                return None;
            }
            let pattern = p.parse_binary_expr(false, 0);
            let guard = p.eat(TokenKind::KwIf).then(|| p.parse_binary_expr(false, 0));
            p.expect(TokenKind::FatArrow, "E1051");
            let body = p.parse_block(false, |k| matches!(k, TokenKind::KwCase | TokenKind::KwEnd));
            Some(p.alloc_merged(
                arm_start,
                body,
                AstNode::MatchArm {
                    pattern,
                    guard,
                    body,
                },
            ))
        });

        self.expect(TokenKind::KwEnd, "E1052");
        self.alloc_from(
            start,
            AstNode::Match {
                scrutinee,
                arms,
            },
        )
    }

    pub(super) fn parse_fn_closure(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance();
        let params = self.parse_param_list();
        let ret_type = self.parse_opt_ret_type();
        self.reject_lbrace("E1053", false);
        let body = self.parse_block_until_end();
        self.alloc_from(
            start,
            AstNode::Closure {
                params,
                ret_type,
                body,
            },
        )
    }

    pub(super) fn parse_pipe_closure(&mut self) -> AstId {
        let start = self.curr.span;
        let params = if self.eat(TokenKind::PipePipe) {
            AstRange::EMPTY
        } else {
            self.advance();
            self.parse_comma_list(TokenKind::Pipe, "E1055", |p| {
                let p_start = p.curr.span;
                let (name, _) = p.expect_ident("E1054")?;
                let ty = p.parse_opt_type_ann();
                Some(p.alloc_from(
                    p_start,
                    AstNode::Param {
                        name,
                        ty,
                        default: None,
                    },
                ))
            })
        };
        let ret_type = self.parse_opt_ret_type();
        let body = if self.eat(TokenKind::KwDo) {
            self.parse_block_until_end()
        } else {
            self.parse_expr()
        };
        self.alloc_merged(
            start,
            body,
            AstNode::Closure {
                params,
                ret_type,
                body,
            },
        )
    }
}
