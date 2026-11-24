use super::Parser;
use crate::ast::{AstId, AstNode, AstRange};
use crate::span::Span;
use crate::token::{BinOp, TokenKind};

impl<'a> Parser<'a> {
    pub(super) fn parse_if_expr(&mut self) -> AstId {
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
                op: BinOp::BitOr,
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

    pub(super) fn parse_match_expr(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `match`
        let scrutinee = self.parse_binary_expr(false, 0);

        self.reject_lbrace("E1050", "`match` must be closed by `end`, not `{}`", true);

        let mut arms = Vec::new();
        while !matches!(self.curr.kind, TokenKind::KwEnd | TokenKind::RBrace | TokenKind::Eof) {
            let arm_start = self.curr.span;
            if !self.expect(TokenKind::KwCase, "E1050", "expected `case` in `match` expression") {
                self.synchronize();
                break;
            }
            let pattern = self.parse_binary_expr(false, 0);
            let guard = self.eat(TokenKind::KwIf).then(|| self.parse_binary_expr(false, 0));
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

    pub(super) fn parse_fn_closure(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `fn`
        let params = self.parse_param_list();
        let ret_type = self.parse_opt_ret_type();
        self.reject_lbrace("E1053", "closure body must be closed by `end`, not `{}`", false);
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

    pub(super) fn parse_pipe_closure(&mut self) -> AstId {
        let start = self.curr.span;
        let params = if self.eat(TokenKind::PipePipe) {
            // Zero-parameter closure `|| expr`
            AstRange::EMPTY
        } else {
            self.advance(); // `|`
            self.parse_comma_list(
                TokenKind::Pipe,
                "E1055",
                "expected `|` after closure parameters",
                |p| {
                    let p_start = p.curr.span;
                    let (name, _) = p.expect_ident("E1054", "expected closure parameter name")?;
                    let ty = p.parse_opt_type_ann();
                    let p_span = p_start.merge(p.prev_span);
                    Some(p.arena.alloc(
                        AstNode::Param {
                            name,
                            ty,
                            default: None,
                        },
                        p_span,
                    ))
                },
            )
        };
        let ret_type = self.parse_opt_ret_type();
        let body = if self.eat(TokenKind::KwDo) {
            self.parse_block_until_end()
        } else {
            self.parse_expr()
        };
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
