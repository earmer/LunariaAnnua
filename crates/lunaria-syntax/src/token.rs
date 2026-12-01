use serde::{Deserialize, Serialize};

use crate::span::{Span, Symbol};

/// A single lexical token with its source byte span.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    /// `true` if at least one newline (`\n`) occurred in the trivia preceding this token.
    pub newline_before: bool,
}

/// Binary operator kind.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Range,
    RangeInclusive,
    Coalesce,
}

/// Unary operator kind.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
}

/// Assignment operator kind.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum AssignOp {
    Assign,
    AddAssign,
    SubAssign,
    MulAssign,
    DivAssign,
    RemAssign,
}

/// Lexical token kind.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum TokenKind {
    // Literals & identifiers
    Ident(Symbol),
    IntLit(i64),
    FloatLit(f64),
    StrLit(Symbol),
    FStrLit,

    // Keywords
    KwLet,
    KwVar,
    KwConst,
    KwFn,
    KwStruct,
    KwRef,
    KwEnum,
    KwInterface,
    KwMatch,
    KwCase,
    KwIf,
    KwThen,
    KwElse,
    KwElif,
    KwWhile,
    KwFor,
    KwIn,
    KwDo,
    KwEnd,
    KwReturn,
    KwBreak,
    KwContinue,
    KwTry,
    KwCatch,
    KwImport,
    KwAs,
    KwPub,
    KwWeak,
    KwInline,
    KwTrue,
    KwFalse,
    KwNil,
    KwAnd,
    KwOr,
    KwNot,

    // Punctuation & delimiters
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Semi,
    Dot,
    DotDot,
    DotDotEq,
    Arrow,
    FatArrow,
    Question,
    QuestionQuestion,
    At,

    // Operators
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Eq,
    EqEq,
    Bang,
    BangEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Amp,
    AmpAmp,
    Pipe,
    PipePipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,

    // Control
    Eof,
    Error,
}

impl TokenKind {
    /// Returns `(BinOp, precedence)` if this token can act as a binary operator.
    /// Higher precedence binds tighter (1 = lowest, 10 = highest).
    #[inline]
    pub const fn binary_op(self) -> Option<(BinOp, u8)> {
        match self {
            Self::QuestionQuestion => Some((BinOp::Coalesce, 1)),
            Self::PipePipe | Self::KwOr => Some((BinOp::Or, 1)),
            Self::AmpAmp | Self::KwAnd => Some((BinOp::And, 2)),
            Self::DotDot => Some((BinOp::Range, 3)),
            Self::DotDotEq => Some((BinOp::RangeInclusive, 3)),
            Self::EqEq => Some((BinOp::Eq, 4)),
            Self::BangEq => Some((BinOp::Ne, 4)),
            Self::Lt => Some((BinOp::Lt, 5)),
            Self::LtEq => Some((BinOp::Le, 5)),
            Self::Gt => Some((BinOp::Gt, 5)),
            Self::GtEq => Some((BinOp::Ge, 5)),
            Self::Pipe => Some((BinOp::BitOr, 6)),
            Self::Caret => Some((BinOp::BitXor, 7)),
            Self::Amp => Some((BinOp::BitAnd, 8)),
            Self::Shl => Some((BinOp::Shl, 9)),
            Self::Shr => Some((BinOp::Shr, 9)),
            Self::Plus => Some((BinOp::Add, 10)),
            Self::Minus => Some((BinOp::Sub, 10)),
            Self::Star => Some((BinOp::Mul, 11)),
            Self::Slash => Some((BinOp::Div, 11)),
            Self::Percent => Some((BinOp::Rem, 11)),
            _ => None,
        }
    }

    /// Returns the assignment operator if this token is an assignment operator.
    #[inline]
    pub const fn assign_op(self) -> Option<AssignOp> {
        match self {
            Self::Eq => Some(AssignOp::Assign),
            Self::PlusEq => Some(AssignOp::AddAssign),
            Self::MinusEq => Some(AssignOp::SubAssign),
            Self::StarEq => Some(AssignOp::MulAssign),
            Self::SlashEq => Some(AssignOp::DivAssign),
            Self::PercentEq => Some(AssignOp::RemAssign),
            _ => None,
        }
    }
}
