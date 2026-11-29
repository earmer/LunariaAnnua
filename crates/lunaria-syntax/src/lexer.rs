use crate::diagnostic::Diagnostics;
use crate::span::{Interner, Span};
use crate::token::{Token, TokenKind};

const KEYWORDS: &[(&[u8], TokenKind)] = &[
    (b"let", TokenKind::KwLet),
    (b"var", TokenKind::KwVar),
    (b"const", TokenKind::KwConst),
    (b"fn", TokenKind::KwFn),
    (b"struct", TokenKind::KwStruct),
    (b"ref", TokenKind::KwRef),
    (b"enum", TokenKind::KwEnum),
    (b"interface", TokenKind::KwInterface),
    (b"match", TokenKind::KwMatch),
    (b"case", TokenKind::KwCase),
    (b"if", TokenKind::KwIf),
    (b"then", TokenKind::KwThen),
    (b"else", TokenKind::KwElse),
    (b"elif", TokenKind::KwElif),
    (b"elseif", TokenKind::KwElif),
    (b"while", TokenKind::KwWhile),
    (b"for", TokenKind::KwFor),
    (b"in", TokenKind::KwIn),
    (b"do", TokenKind::KwDo),
    (b"end", TokenKind::KwEnd),
    (b"return", TokenKind::KwReturn),
    (b"break", TokenKind::KwBreak),
    (b"continue", TokenKind::KwContinue),
    (b"try", TokenKind::KwTry),
    (b"catch", TokenKind::KwCatch),
    (b"import", TokenKind::KwImport),
    (b"as", TokenKind::KwAs),
    (b"pub", TokenKind::KwPub),
    (b"weak", TokenKind::KwWeak),
    (b"inline", TokenKind::KwInline),
    (b"true", TokenKind::KwTrue),
    (b"false", TokenKind::KwFalse),
    (b"nil", TokenKind::KwNil),
    (b"and", TokenKind::KwAnd),
    (b"or", TokenKind::KwOr),
    (b"not", TokenKind::KwNot),
];

/// Zero-allocation streaming lexer over `&[u8]` with `lasso` string interning.
pub struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
    interner: &'a mut Interner,
}

impl<'a> Lexer<'a> {
    /// Creates a new lexer over `src`, interning identifiers and strings into `interner`.
    pub fn new(src: &'a [u8], interner: &'a mut Interner) -> Self {
        Self {
            src,
            pos: 0,
            interner,
        }
    }

    /// Returns the underlying source bytes.
    #[inline]
    pub fn source(&self) -> &'a [u8] {
        self.src
    }

    /// Returns a shared reference to the string interner.
    #[inline]
    pub fn interner(&self) -> &Interner {
        self.interner
    }

    /// Returns a mutable reference to the string interner.
    #[inline]
    pub fn interner_mut(&mut self) -> &mut Interner {
        self.interner
    }

    #[inline]
    pub(crate) fn swap_range(&mut self, src: &'a [u8], pos: usize) -> (&'a [u8], usize) {
        let prev = (self.src, self.pos);
        self.src = src;
        self.pos = pos;
        prev
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    #[inline]
    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    #[inline]
    fn eat_pair(&mut self, a: u8, b: u8) -> bool {
        if self.src.get(self.pos..self.pos + 2) == Some(&[a, b]) {
            self.pos += 2;
            true
        } else {
            false
        }
    }

    #[inline]
    fn eat_map(&mut self, opts: &[(u8, TokenKind)], fallback: TokenKind) -> TokenKind {
        for &(b, kind) in opts {
            if self.eat(b) {
                return kind;
            }
        }
        fallback
    }

    #[inline]
    fn skip_while(&mut self, mut pred: impl FnMut(u8) -> bool) {
        while let Some(b) = self.peek() {
            if !pred(b) {
                break;
            }
            self.pos += 1;
        }
    }

    fn err(&self, diags: &mut Diagnostics, start: u32, code: &str, msg: &str) -> TokenKind {
        diags.error(self.src, code, msg, Span::new(start, self.pos as u32));
        TokenKind::Error
    }

    fn skip_trivia(&mut self, diags: &mut Diagnostics) -> bool {
        let mut saw_newline = false;
        loop {
            while let Some(b) = self.peek() {
                if !b.is_ascii_whitespace() {
                    break;
                }
                if b == b'\n' {
                    saw_newline = true;
                }
                self.pos += 1;
            }
            if self.eat_pair(b'-', b'-') || self.eat_pair(b'/', b'/') {
                self.skip_while(|b| b != b'\n');
                continue;
            }
            if self.eat_pair(b'/', b'*') {
                let start = (self.pos - 2) as u32;
                let mut depth = 1u32;
                while depth > 0 {
                    if self.eat_pair(b'/', b'*') {
                        depth += 1;
                    } else if self.eat_pair(b'*', b'/') {
                        depth -= 1;
                    } else if let Some(b) = self.peek() {
                        if b == b'\n' {
                            saw_newline = true;
                        }
                        self.pos += 1;
                    } else {
                        self.err(diags, start, "E0001", "unterminated block comment");
                        break;
                    }
                }
                continue;
            }
            break;
        }
        saw_newline
    }

    /// Scans and returns the next token.
    pub fn next_token(&mut self, diags: &mut Diagnostics) -> Token {
        let newline_before = self.skip_trivia(diags);
        let start = self.pos as u32;
        let Some(b) = self.peek() else {
            return Token {
                kind: TokenKind::Eof,
                span: Span::new(start, start),
                newline_before,
            };
        };
        self.pos += 1;

        let kind = match b {
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b',' => TokenKind::Comma,
            b':' => TokenKind::Colon,
            b';' => TokenKind::Semi,
            b'@' => TokenKind::At,
            b'~' => TokenKind::Tilde,
            b'^' => TokenKind::Caret,
            b'?' => self.eat_map(&[(b'?', TokenKind::QuestionQuestion)], TokenKind::Question),
            b'+' => self.eat_map(&[(b'=', TokenKind::PlusEq)], TokenKind::Plus),
            b'*' => self.eat_map(&[(b'=', TokenKind::StarEq)], TokenKind::Star),
            b'/' => self.eat_map(&[(b'=', TokenKind::SlashEq)], TokenKind::Slash),
            b'%' => self.eat_map(&[(b'=', TokenKind::PercentEq)], TokenKind::Percent),
            b'!' => self.eat_map(&[(b'=', TokenKind::BangEq)], TokenKind::Bang),
            b'&' => self.eat_map(&[(b'&', TokenKind::AmpAmp)], TokenKind::Amp),
            b'|' => self.eat_map(&[(b'|', TokenKind::PipePipe)], TokenKind::Pipe),
            b'-' => self
                .eat_map(&[(b'>', TokenKind::Arrow), (b'=', TokenKind::MinusEq)], TokenKind::Minus),
            b'=' => {
                self.eat_map(&[(b'=', TokenKind::EqEq), (b'>', TokenKind::FatArrow)], TokenKind::Eq)
            }
            b'<' => self.eat_map(&[(b'=', TokenKind::LtEq), (b'<', TokenKind::Shl)], TokenKind::Lt),
            b'>' => self.eat_map(&[(b'=', TokenKind::GtEq), (b'>', TokenKind::Shr)], TokenKind::Gt),
            b'.' if self.eat(b'.') => {
                self.eat_map(&[(b'=', TokenKind::DotDotEq)], TokenKind::DotDot)
            }
            b'.' => TokenKind::Dot,
            b'"' => self.lex_string(start, diags),
            b'f' if self.peek() == Some(b'"') => {
                self.pos += 1;
                self.lex_fstring(start, diags)
            }
            b'0'..=b'9' => self.lex_number(start, b, diags),
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => self.lex_ident_or_keyword(start),
            _ => self.err(diags, start, "E0002", &format!("unexpected character 0x{b:02X}")),
        };
        Token {
            kind,
            span: Span::new(start, self.pos as u32),
            newline_before,
        }
    }

    fn lex_ident_or_keyword(&mut self, start: u32) -> TokenKind {
        self.skip_while(|b| b.is_ascii_alphanumeric() || b == b'_');
        let slice = &self.src[start as usize..self.pos];
        if let Some(&(_, kw)) = KEYWORDS.iter().find(|&&(kw, _)| kw == slice) {
            return kw;
        }
        let text = core::str::from_utf8(slice).unwrap_or("");
        TokenKind::Ident(self.interner.intern(text))
    }

    fn lex_number(&mut self, start: u32, first: u8, diags: &mut Diagnostics) -> TokenKind {
        if first == b'0'
            && let Some(radix) = match self.peek() {
                Some(b'x' | b'X') => Some(16),
                Some(b'b' | b'B') => Some(2),
                Some(b'o' | b'O') => Some(8),
                _ => None,
            }
        {
            self.pos += 1;
            let digits_start = self.pos;
            self.skip_while(|b| b == b'_' || (b as char).is_digit(radix));
            let raw = &self.src[digits_start..self.pos];
            if !raw.iter().any(|&b| b != b'_') {
                return self.err(diags, start, "E0005", "expected digits after radix prefix");
            }
            return self.parse_int(start, raw, i64::from(radix), diags);
        }

        self.skip_while(|b| b.is_ascii_digit() || b == b'_');
        let mut is_float = false;
        if self.peek() == Some(b'.')
            && self.src.get(self.pos + 1).is_some_and(|c| c.is_ascii_digit())
        {
            is_float = true;
            self.pos += 1;
            self.skip_while(|b| b.is_ascii_digit() || b == b'_');
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            self.skip_while(|b| b.is_ascii_digit() || b == b'_');
        }

        let raw = &self.src[start as usize..self.pos];
        if !is_float {
            return self.parse_int(start, raw, 10, diags);
        }
        let clean: String =
            core::str::from_utf8(raw).unwrap_or("").chars().filter(|&c| c != '_').collect();
        match clean.parse::<f64>() {
            Ok(val) => TokenKind::FloatLit(val),
            Err(_) => self.err(diags, start, "E0003", "invalid float literal"),
        }
    }

    fn parse_int(&self, start: u32, raw: &[u8], radix: i64, diags: &mut Diagnostics) -> TokenKind {
        let mut value: i64 = 0;
        for &b in raw {
            let Some(digit) = (b as char).to_digit(radix as u32) else {
                continue;
            };
            let Some(next) = value.checked_mul(radix).and_then(|v| v.checked_add(i64::from(digit)))
            else {
                return self.err(diags, start, "E0004", "integer literal overflow");
            };
            value = next;
        }
        TokenKind::IntLit(value)
    }

    fn lex_string(&mut self, start: u32, diags: &mut Diagnostics) -> TokenKind {
        let content_start = self.pos;
        let mut has_escape = false;
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    let raw = &self.src[content_start..self.pos];
                    self.pos += 1;
                    let text = if !has_escape {
                        core::str::from_utf8(raw)
                            .map(str::to_owned)
                            .map_err(|_| ("E0006", "invalid UTF-8 in string literal"))
                    } else {
                        unescape_string(raw).map_err(|msg| ("E0007", msg))
                    };
                    return match text {
                        Ok(s) => TokenKind::StrLit(self.interner.intern(&s)),
                        Err((code, msg)) => self.err(diags, start, code, msg),
                    };
                }
                b'\\' => {
                    has_escape = true;
                    self.pos += 1 + usize::from(self.peek().is_some());
                }
                b'\n' => break,
                _ => self.pos += 1,
            }
        }
        self.err(diags, start, "E0008", "unterminated string literal")
    }

    fn lex_fstring(&mut self, start: u32, diags: &mut Diagnostics) -> TokenKind {
        let mut brace_depth: usize = 0;
        let mut in_nested_str = false;
        while let Some(b) = self.peek() {
            if in_nested_str {
                match b {
                    b'\\' => self.pos += 1 + usize::from(self.src.get(self.pos + 1).is_some()),
                    b'"' => {
                        in_nested_str = false;
                        self.pos += 1;
                    }
                    b'\n' => break,
                    _ => self.pos += 1,
                }
                continue;
            }
            if brace_depth > 0 {
                match b {
                    b'"' => {
                        in_nested_str = true;
                        self.pos += 1;
                    }
                    b'{' => {
                        brace_depth += 1;
                        self.pos += 1;
                    }
                    b'}' => {
                        brace_depth -= 1;
                        self.pos += 1;
                    }
                    _ => self.pos += 1,
                }
                continue;
            }
            match b {
                b'"' => {
                    self.pos += 1;
                    return TokenKind::FStrLit;
                }
                b'\\' => {
                    self.pos += 1 + usize::from(self.src.get(self.pos + 1).is_some());
                }
                b'{' => {
                    if self.src.get(self.pos + 1) == Some(&b'{') {
                        self.pos += 2;
                    } else {
                        brace_depth = 1;
                        self.pos += 1;
                    }
                }
                b'}' => {
                    if self.src.get(self.pos + 1) == Some(&b'}') {
                        self.pos += 2;
                    } else {
                        self.pos += 1;
                    }
                }
                b'\n' => break,
                _ => self.pos += 1,
            }
        }
        self.err(diags, start, "E0008", "unterminated format string literal")
    }
}

pub(crate) fn unescape_string(bytes: &[u8]) -> Result<String, &'static str> {
    let raw = core::str::from_utf8(bytes).map_err(|_| "invalid UTF-8 in string literal")?;
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match chars.next() {
            Some('n') => '\n',
            Some('r') => '\r',
            Some('t') => '\t',
            Some('\\') => '\\',
            Some('"') => '"',
            Some('0') => '\0',
            Some(_) => return Err("unknown escape sequence"),
            None => return Err("unterminated escape sequence"),
        });
    }
    Ok(out)
}
