mod control;
mod decl;
mod expr;
mod stmt;
mod ty;

use crate::ast::{AstArena, AstId, AstNode, AstRange};
use crate::diagnostic::Diagnostics;
use crate::lexer::Lexer;
use crate::span::{Interner, Span, Symbol};
use crate::token::{Token, TokenKind};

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
    pub(super) fn advance(&mut self) -> Token {
        let prev = self.curr;
        self.prev_span = prev.span;
        self.curr = match self.peeked.take() {
            Some(tok) => tok,
            None => self.lexer.next_token(&mut self.diagnostics),
        };
        prev
    }

    #[inline]
    pub(super) fn peek(&mut self) -> Token {
        if let Some(tok) = self.peeked {
            return tok;
        }
        let tok = self.lexer.next_token(&mut self.diagnostics);
        self.peeked = Some(tok);
        tok
    }

    #[inline]
    pub(super) fn eat(&mut self, kind: TokenKind) -> bool {
        if self.curr.kind == kind {
            self.advance();
            true
        } else {
            false
        }
    }

    pub(super) fn expect(&mut self, kind: TokenKind, code: &str, msg: &str) -> bool {
        if self.curr.kind == kind {
            self.advance();
            true
        } else {
            self.error_here(code, msg);
            false
        }
    }

    pub(super) fn expect_ident(&mut self, code: &str, msg: &str) -> Option<(Symbol, Span)> {
        if let TokenKind::Ident(sym) = self.curr.kind {
            let span = self.curr.span;
            self.advance();
            Some((sym, span))
        } else {
            self.error_here(code, msg);
            None
        }
    }

    pub(super) fn error_here(&mut self, code: &str, msg: impl Into<String>) {
        self.diagnostics.error(self.lexer.source(), code, msg, self.curr.span);
    }

    pub(super) fn alloc_error(&mut self, span: Span) -> AstId {
        self.arena.alloc(AstNode::Error, span)
    }

    /// Skips tokens until a likely statement or item boundary for error recovery.
    pub(super) fn synchronize(&mut self) {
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
    // Shared parsing helpers
    // -------------------------------------------------------------------------

    /// Parses a comma-separated list of items terminated by `close` (or `Eof`),
    /// then expects `close`. The caller has already consumed the opening delimiter.
    /// Returning `None` from `parse_item` stops the loop early (e.g. on syntax error).
    pub(super) fn parse_comma_list<F>(
        &mut self,
        close: TokenKind,
        close_code: &str,
        close_msg: &str,
        mut parse_item: F,
    ) -> AstRange
    where
        F: FnMut(&mut Self) -> Option<AstId>,
    {
        let mut items = Vec::new();
        while self.curr.kind != close && self.curr.kind != TokenKind::Eof {
            let Some(item) = parse_item(self) else {
                break;
            };
            items.push(item);
            if !self.eat(TokenKind::Comma) {
                break;
            }
        }
        self.expect(close, close_code, close_msg);
        self.arena.alloc_list(&items)
    }

    /// Parses `.ident` segments following an already-parsed leading `(Symbol, Span)`.
    pub(super) fn parse_ident_path_tail(
        &mut self,
        first: (Symbol, Span),
        seg_code: &str,
        seg_msg: &str,
    ) -> AstRange {
        let mut segments = vec![self.arena.alloc(AstNode::Ident(first.0), first.1)];
        while self.eat(TokenKind::Dot) {
            if let Some((seg, seg_span)) = self.expect_ident(seg_code, seg_msg) {
                segments.push(self.arena.alloc(AstNode::Ident(seg), seg_span));
            } else {
                break;
            }
        }
        self.arena.alloc_list(&segments)
    }

    /// Parses an optional `-> Type` return type annotation.
    pub(super) fn parse_opt_ret_type(&mut self) -> Option<AstId> {
        self.eat(TokenKind::Arrow).then(|| self.parse_type())
    }

    /// Parses an optional `: Type` type annotation.
    pub(super) fn parse_opt_type_ann(&mut self) -> Option<AstId> {
        self.eat(TokenKind::Colon).then(|| self.parse_type())
    }

    /// Emits an error if the current token is `{` (on `end`-closed constructs).
    pub(super) fn reject_lbrace(&mut self, code: &str, msg: &str, consume: bool) {
        if self.curr.kind == TokenKind::LBrace {
            self.error_here(code, msg);
            if consume {
                self.advance();
            }
        }
    }

    /// Returns `Some(sym)` if the current tokens are `arena struct`.
    pub(super) fn is_arena_struct_start(&mut self) -> Option<Symbol> {
        if let TokenKind::Ident(sym) = self.curr.kind
            && self.lexer.interner().resolve(sym) == "arena"
            && self.peek().kind == TokenKind::KwStruct
        {
            Some(sym)
        } else {
            None
        }
    }
}
