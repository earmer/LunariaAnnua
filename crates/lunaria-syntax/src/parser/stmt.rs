use super::Parser;
use crate::ast::{AstId, AstNode};
use crate::token::TokenKind;

impl<'a> Parser<'a> {
    pub(super) fn parse_block(
        &mut self,
        close_end: bool,
        mut stop: impl FnMut(TokenKind) -> bool,
    ) -> AstId {
        let start = self.curr.span;
        let mut stmts = Vec::new();
        while self.curr.kind != TokenKind::Eof && !stop(self.curr.kind) {
            if self.eat(TokenKind::Semi) {
                continue;
            }
            let before = self.curr.span;
            stmts.push(self.parse_stmt());
            if self.curr.span == before && self.curr.kind != TokenKind::Eof {
                self.advance();
            }
        }
        if close_end && !self.eat(TokenKind::KwEnd) {
            if self.curr.kind == TokenKind::Eof && self.else_if_hint {
                self.else_if_hint = false;
                self.diagnostics.error(
                    self.lexer.source(),
                    "E1027",
                    "expected `end` to close block (use `elseif` instead of `else if` to chain branches)",
                    self.curr.span,
                );
            } else {
                self.error_code("E1027");
            }
        }
        let stmts = self.arena.alloc_list(&stmts);
        self.alloc_from(
            start,
            AstNode::Block {
                stmts,
            },
        )
    }

    pub(super) fn parse_block_until_end(&mut self) -> AstId {
        self.parse_block(true, |k| k == TokenKind::KwEnd)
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
            TokenKind::KwReturn => self.parse_jump_stmt(|value| AstNode::Return {
                value,
            }),
            TokenKind::KwBreak => self.parse_jump_stmt(|value| AstNode::Break {
                value,
            }),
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
        self.advance();
        let name = match self.expect_ident_or_sync(start, "E1028") {
            Ok(n) => n,
            Err(e) => return e,
        };
        let ty = self.parse_opt_type_ann();
        let init = self.eat(TokenKind::Eq).then(|| self.parse_expr());
        self.eat(TokenKind::Semi);
        self.alloc_from(
            start,
            AstNode::VarDecl {
                is_mut,
                is_const,
                name,
                ty,
                init,
            },
        )
    }

    fn parse_while_stmt(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance();
        let cond = self.parse_binary_expr(false, 0);
        self.expect(TokenKind::KwDo, "E1029");
        let body = self.parse_block_until_end();
        self.alloc_from(
            start,
            AstNode::While {
                cond,
                body,
            },
        )
    }

    fn parse_for_stmt(&mut self) -> AstId {
        let start = self.curr.span;
        self.advance();
        let first = match self.expect_ident_or_sync(start, "E1030") {
            Ok(n) => n,
            Err(e) => return e,
        };
        let (index, binding) = if self.eat(TokenKind::Comma) {
            match self.expect_ident_or_sync(start, "E1031") {
                Ok(second) => (Some(first), second),
                Err(e) => return e,
            }
        } else {
            (None, first)
        };
        self.expect(TokenKind::KwIn, "E1032");
        let iter = self.parse_binary_expr(false, 0);
        self.expect(TokenKind::KwDo, "E1033");
        let body = self.parse_block_until_end();
        self.alloc_from(
            start,
            AstNode::For {
                index,
                binding,
                iter,
                body,
            },
        )
    }

    fn parse_jump_stmt(&mut self, make: fn(Option<AstId>) -> AstNode) -> AstId {
        let start = self.curr.span;
        self.advance();
        let value = if self.curr.newline_before
            || matches!(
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
        self.alloc_from(start, make(value))
    }

    fn parse_expr_or_assign_stmt(&mut self) -> AstId {
        let start = self.curr.span;
        let expr = self.parse_expr();
        if let Some(op) = self.curr.kind.assign_op() {
            self.advance();
            let value = self.parse_expr();
            self.eat(TokenKind::Semi);
            return self.alloc_from(
                start,
                AstNode::Assign {
                    target: expr,
                    op,
                    value,
                },
            );
        }
        self.eat(TokenKind::Semi);
        self.alloc_from(
            start,
            AstNode::ExprStmt {
                expr,
            },
        )
    }
}
