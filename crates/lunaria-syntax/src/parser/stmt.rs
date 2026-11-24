use super::Parser;
use crate::ast::{AstId, AstNode, AstRange};
use crate::token::TokenKind;

impl<'a> Parser<'a> {
    fn parse_block_stmts_until(&mut self, mut stop: impl FnMut(TokenKind) -> bool) -> AstRange {
        let mut stmts = Vec::new();
        while self.curr.kind != TokenKind::Eof && !stop(self.curr.kind) {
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
        self.arena.alloc_list(&stmts)
    }

    pub(super) fn parse_block_until_end(&mut self) -> AstId {
        let start = self.curr.span;
        let stmts = self.parse_block_stmts_until(|k| k == TokenKind::KwEnd);
        self.expect(TokenKind::KwEnd, "E1027", "expected `end` to close block");
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Block {
                stmts,
            },
            span,
        )
    }

    pub(super) fn parse_block_until_branch_end(&mut self) -> AstId {
        let start = self.curr.span;
        let stmts = self.parse_block_stmts_until(|k| {
            matches!(k, TokenKind::KwEnd | TokenKind::KwElse | TokenKind::KwElif)
        });
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Block {
                stmts,
            },
            span,
        )
    }

    pub(super) fn parse_block_until_case_or_end(&mut self) -> AstId {
        let start = self.curr.span;
        let stmts =
            self.parse_block_stmts_until(|k| matches!(k, TokenKind::KwCase | TokenKind::KwEnd));
        let span = start.merge(self.prev_span);
        self.arena.alloc(
            AstNode::Block {
                stmts,
            },
            span,
        )
    }

    pub(super) fn parse_stmt(&mut self) -> AstId {
        if self.is_arena_struct_start().is_some() {
            return self.parse_top_level_item();
        }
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

        let ty = self.parse_opt_type_ann();
        let init = self.eat(TokenKind::Eq).then(|| self.parse_expr());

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

    fn parse_opt_stmt_value(&mut self) -> Option<AstId> {
        if matches!(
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
        }
    }

    fn parse_return_stmt(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance(); // `return`
        let value = self.parse_opt_stmt_value();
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
        let value = self.parse_opt_stmt_value();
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
}
