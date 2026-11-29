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

const DIAG_MSGS: &[(&str, &str)] = &[
    ("E1001", "expected `fn`, `struct`, `ref struct`, `enum`, or `interface` after modifiers"),
    ("E1002", "expected capability name after `@`"),
    ("E1003", "expected module path after `import`"),
    ("E1004", "expected identifier after `.` in import path"),
    ("E1005", "expected alias identifier after `as`"),
    ("E1006", "expected function or receiver name"),
    ("E1007", "expected `:` or `end`-delimited function body"),
    ("E1008", "expected `(` for parameter list"),
    ("E1009", "expected parameter name"),
    ("E1010", "expected `)`"),
    ("E1011", "expected struct name"),
    ("E1012", "struct declaration must be closed by `end`, not `{}`"),
    ("E1013", "expected field name"),
    ("E1014", "expected `:` after field name"),
    ("E1015", "expected `end` to close struct declaration"),
    ("E1016", "expected enum name"),
    ("E1017", "enum declaration must be closed by `end`, not `{}`"),
    ("E1018", "expected enum variant name"),
    ("E1019", "expected `)` after enum variant payload"),
    ("E1020", "expected `end` to close enum declaration"),
    ("E1021", "expected `]` in dynamic array type `[..]T`"),
    ("E1022", "expected `]` after map key type `[K]V`"),
    ("E1023", "expected `(` in function type"),
    ("E1024", "expected `)` in function type"),
    ("E1025", "expected type segment after `.`"),
    ("E1026", "expected type"),
    ("E1027", "expected `end` to close block"),
    ("E1028", "expected variable name"),
    ("E1029", "expected `do` after `while` condition"),
    ("E1030", "expected loop variable after `for`"),
    ("E1031", "expected value binding after `,`"),
    ("E1032", "expected `in` in `for` loop"),
    ("E1033", "expected `do` after `for` iterator"),
    ("E1034", "expected error binding name after `|`"),
    ("E1035", "expected `|` after error binding"),
    ("E1036", "expected field or method name after `.`"),
    ("E1037", "expected `]` after index expression"),
    ("E1038", "expected `)` after call arguments"),
    ("E1039", "expected field name in struct literal"),
    ("E1040", "expected `}` after struct literal"),
    ("E1041", "expected `=` between map key and value"),
    ("E1042", "expected `}` after map literal"),
    ("E1043", "expected `)` after expression"),
    ("E1044", "expected `]` after array literal"),
    ("E1045", "expected expression"),
    ("E1046", "expected capture identifier in `|ident|`"),
    ("E1048", "expected `then` after `if` condition"),
    ("E1049", "expected `end` to close `if`"),
    ("E1050", "expected `case` in `end`-delimited `match`"),
    ("E1051", "expected `=>` in `match` arm"),
    ("E1052", "expected `end` to close `match`"),
    ("E1053", "closure body must be closed by `end`, not `{}`"),
    ("E1054", "expected closure parameter name"),
    ("E1055", "expected `|` after closure parameters"),
    ("E1056", "expected interface name"),
    ("E1057", "interface declaration must be closed by `end`, not `{}`"),
    ("E1058", "expected `fn` in interface declaration"),
    ("E1059", "expected method name in interface"),
    ("E1060", "expected `end` to close interface declaration"),
    ("E1061", "expected `do` after `catch` (not `{}`)"),
    ("E1062", "expected enum variant name after `.`"),
    ("E1063", "maximum nesting depth (512) exceeded"),
    ("E1064", "unmatched `}` in format string (use `}}` for a literal brace)"),
    ("E1065", "unclosed `{` in format string"),
    ("E1066", "empty interpolation expression in format string"),
    ("E1067", "invalid format specifier in format string"),
    ("E1068", "use `elseif` instead of `else if` (or place `if` on a new line for a nested `if`)"),
];

pub const MAX_RECURSION_DEPTH: usize = 512;

fn diag_msg(code: &str) -> &'static str {
    DIAG_MSGS.iter().find(|&&(c, _)| c == code).map_or("syntax error", |&(_, m)| m)
}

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
    depth: usize,
}

impl<'a> Parser<'a> {
    /// Creates a new parser for `source`, interning strings into `interner`.
    pub fn new(source: &'a [u8], interner: &'a mut Interner) -> Self {
        let mut lexer = Lexer::new(source, interner);
        let mut diagnostics = Diagnostics::new();
        let curr = lexer.next_token(&mut diagnostics);
        let n = (source.len() / 8).max(16);
        Self {
            lexer,
            curr,
            peeked: None,
            prev_span: Span::default(),
            arena: AstArena::with_capacity(n, n),
            diagnostics,
            depth: 0,
        }
    }

    /// Parses a complete `.luna` module and returns `(root, arena, diagnostics)`.
    pub fn parse_module(mut self) -> (AstId, AstArena, Diagnostics) {
        let start = self.curr.span;
        let mut items = Vec::new();
        while self.curr.kind != TokenKind::Eof {
            if self.eat(TokenKind::Semi) {
                continue;
            }
            let before = self.curr.span;
            items.push(self.parse_top_level_item());
            if self.curr.span == before && self.curr.kind != TokenKind::Eof {
                self.advance();
            }
        }
        let items = self.arena.alloc_list(&items);
        let root = self.alloc_from(
            start,
            AstNode::Module {
                items,
            },
        );
        (root, self.arena, self.diagnostics)
    }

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

    pub(super) fn error_code(&mut self, code: &str) {
        self.diagnostics.error(self.lexer.source(), code, diag_msg(code), self.curr.span);
    }

    pub(super) fn expect(&mut self, kind: TokenKind, code: &str) -> bool {
        if self.eat(kind) {
            true
        } else {
            self.error_code(code);
            false
        }
    }

    pub(super) fn expect_ident(&mut self, code: &str) -> Option<(Symbol, Span)> {
        if let TokenKind::Ident(sym) = self.curr.kind {
            let span = self.curr.span;
            self.advance();
            Some((sym, span))
        } else {
            self.error_code(code);
            None
        }
    }

    pub(super) fn expect_ident_or_sync(
        &mut self,
        start: Span,
        code: &str,
    ) -> Result<Symbol, AstId> {
        if let Some((sym, _)) = self.expect_ident(code) {
            Ok(sym)
        } else {
            self.synchronize();
            Err(self.arena.alloc(AstNode::Error, start.merge(self.prev_span)))
        }
    }

    #[inline]
    pub(super) fn alloc_from(&mut self, start: Span, node: AstNode) -> AstId {
        self.arena.alloc(node, start.merge(self.prev_span))
    }

    #[inline]
    pub(super) fn alloc_merged(&mut self, start: Span, end_id: AstId, node: AstNode) -> AstId {
        self.arena.alloc(node, start.merge(self.arena.span(end_id)))
    }

    pub(super) fn synchronize(&mut self) {
        while self.curr.kind != TokenKind::Eof {
            if self.eat(TokenKind::Semi) {
                return;
            }
            if matches!(
                self.curr.kind,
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
                    | TokenKind::At
            ) {
                return;
            }
            self.advance();
        }
    }

    pub(super) fn parse_comma_list<F>(
        &mut self,
        close: TokenKind,
        close_code: &str,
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
        self.expect(close, close_code);
        self.arena.alloc_list(&items)
    }

    pub(super) fn parse_end_block_items<F>(&mut self, mut parse_item: F) -> AstRange
    where
        F: FnMut(&mut Self) -> Option<AstId>,
    {
        let mut items = Vec::new();
        while !matches!(self.curr.kind, TokenKind::KwEnd | TokenKind::RBrace | TokenKind::Eof) {
            if self.eat(TokenKind::Semi) {
                continue;
            }
            let Some(item) = parse_item(self) else {
                self.synchronize();
                break;
            };
            items.push(item);
        }
        self.arena.alloc_list(&items)
    }

    pub(super) fn parse_ident_path_tail(&mut self, first: (Symbol, Span), code: &str) -> AstRange {
        let mut segments = vec![self.arena.alloc(AstNode::Ident(first.0), first.1)];
        while self.eat(TokenKind::Dot) {
            let Some((seg, seg_span)) = self.expect_ident(code) else {
                break;
            };
            segments.push(self.arena.alloc(AstNode::Ident(seg), seg_span));
        }
        self.arena.alloc_list(&segments)
    }

    pub(super) fn parse_opt_ret_type(&mut self) -> Option<AstId> {
        self.eat(TokenKind::Arrow).then(|| self.parse_type())
    }

    pub(super) fn parse_opt_type_ann(&mut self) -> Option<AstId> {
        self.eat(TokenKind::Colon).then(|| self.parse_type())
    }

    pub(super) fn reject_lbrace(&mut self, code: &str, consume: bool) {
        if self.curr.kind == TokenKind::LBrace {
            self.error_code(code);
            if consume {
                self.advance();
            }
        }
    }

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
