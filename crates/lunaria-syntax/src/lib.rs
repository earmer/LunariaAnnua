//! Lunaria syntax front-end: zero-allocation lexer, Odin-style single-pass parser,
//! flat AST arena, and compact JSON diagnostics.

pub mod ast;
pub mod diagnostic;
pub mod lexer;
pub mod parser;
pub mod span;
pub mod token;

pub use ast::{
    AstArena, AstId, AstNode, AstRange, CapabilityKind, FormatAlign, FormatKind, FormatSpec,
};
pub use diagnostic::{Diagnostic, Diagnostics, Severity, line_col_from_offset};
pub use lexer::Lexer;
pub use parser::{ParseResult, Parser};
pub use span::{Interner, Span, Symbol};
pub use token::{AssignOp, BinOp, Token, TokenKind, UnaryOp};

/// Parses a UTF-8 `.luna` source string into a flat AST arena, interner, and diagnostics.
pub fn parse(source: &str) -> ParseResult {
    parse_bytes(source.as_bytes())
}

/// Parses raw `.luna` source bytes into a flat AST arena, interner, and diagnostics.
pub fn parse_bytes(source: &[u8]) -> ParseResult {
    let mut interner = Interner::new();
    let (root, arena, diagnostics) = {
        let parser = Parser::new(source, &mut interner);
        parser.parse_module()
    };
    ParseResult {
        root,
        arena,
        interner,
        diagnostics,
    }
}
