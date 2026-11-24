use crate::diagnostic::Diagnostics;
use crate::span::{Interner, Span};
use crate::token::{Token, TokenKind};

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

    /// Returns the current byte without advancing, or `None` at EOF.
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    /// Returns the byte at `pos + offset` without advancing.
    #[inline]
    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.src.get(self.pos + offset).copied()
    }

    /// Advances by one byte and returns it.
    #[inline]
    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    /// Consumes `expected` if it is the next byte.
    #[inline]
    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Skips whitespace and comments (`-- ...`, `// ...`, and nested `/* ... */`).
    fn skip_trivia(&mut self, diags: &mut Diagnostics) {
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() {
                    self.pos += 1;
                } else {
                    break;
                }
            }

            if self.peek() == Some(b'-') && self.peek_at(1) == Some(b'-') {
                self.pos += 2;
                while let Some(b) = self.peek() {
                    self.pos += 1;
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }

            if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'/') {
                self.pos += 2;
                while let Some(b) = self.peek() {
                    self.pos += 1;
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }

            if self.peek() == Some(b'/') && self.peek_at(1) == Some(b'*') {
                let start = self.pos as u32;
                self.pos += 2;
                let mut depth = 1u32;
                while depth > 0 {
                    match (self.peek(), self.peek_at(1)) {
                        (Some(b'/'), Some(b'*')) => {
                            self.pos += 2;
                            depth += 1;
                        }
                        (Some(b'*'), Some(b'/')) => {
                            self.pos += 2;
                            depth -= 1;
                        }
                        (Some(_), _) => {
                            self.pos += 1;
                        }
                        (None, _) => {
                            let span = Span::new(start, self.pos as u32);
                            diags.error(self.src, "E0001", "unterminated block comment", span);
                            break;
                        }
                    }
                }
                continue;
            }

            break;
        }
    }

    /// Scans and returns the next token.
    pub fn next_token(&mut self, diags: &mut Diagnostics) -> Token {
        self.skip_trivia(diags);

        let start = self.pos as u32;
        let Some(b) = self.bump() else {
            return Token {
                kind: TokenKind::Eof,
                span: Span::new(start, start),
            };
        };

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
            b'?' => {
                if self.eat(b'?') {
                    TokenKind::QuestionQuestion
                } else {
                    TokenKind::Question
                }
            }
            b'@' => TokenKind::At,
            b'~' => TokenKind::Tilde,
            b'^' => TokenKind::Caret,

            b'.' => {
                if self.eat(b'.') {
                    if self.eat(b'=') {
                        TokenKind::DotDotEq
                    } else {
                        TokenKind::DotDot
                    }
                } else {
                    TokenKind::Dot
                }
            }

            b'+' => {
                if self.eat(b'=') {
                    TokenKind::PlusEq
                } else {
                    TokenKind::Plus
                }
            }
            b'-' => {
                if self.eat(b'>') {
                    TokenKind::Arrow
                } else if self.eat(b'=') {
                    TokenKind::MinusEq
                } else {
                    TokenKind::Minus
                }
            }
            b'*' => {
                if self.eat(b'=') {
                    TokenKind::StarEq
                } else {
                    TokenKind::Star
                }
            }
            b'/' => {
                if self.eat(b'=') {
                    TokenKind::SlashEq
                } else {
                    TokenKind::Slash
                }
            }
            b'%' => {
                if self.eat(b'=') {
                    TokenKind::PercentEq
                } else {
                    TokenKind::Percent
                }
            }
            b'=' => {
                if self.eat(b'=') {
                    TokenKind::EqEq
                } else if self.eat(b'>') {
                    TokenKind::FatArrow
                } else {
                    TokenKind::Eq
                }
            }
            b'!' => {
                if self.eat(b'=') {
                    TokenKind::BangEq
                } else {
                    TokenKind::Bang
                }
            }
            b'<' => {
                if self.eat(b'=') {
                    TokenKind::LtEq
                } else if self.eat(b'<') {
                    TokenKind::Shl
                } else {
                    TokenKind::Lt
                }
            }
            b'>' => {
                if self.eat(b'=') {
                    TokenKind::GtEq
                } else if self.eat(b'>') {
                    TokenKind::Shr
                } else {
                    TokenKind::Gt
                }
            }
            b'&' => {
                if self.eat(b'&') {
                    TokenKind::AmpAmp
                } else {
                    TokenKind::Amp
                }
            }
            b'|' => {
                if self.eat(b'|') {
                    TokenKind::PipePipe
                } else {
                    TokenKind::Pipe
                }
            }

            b'"' => self.lex_string(start, diags),
            b'0'..=b'9' => self.lex_number(start, b, diags),
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => self.lex_ident_or_keyword(start),

            _ => {
                let span = Span::new(start, self.pos as u32);
                diags.error(self.src, "E0002", format!("unexpected character 0x{b:02X}"), span);
                TokenKind::Error
            }
        };

        Token {
            kind,
            span: Span::new(start, self.pos as u32),
        }
    }

    fn lex_ident_or_keyword(&mut self, start: u32) -> TokenKind {
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let slice = &self.src[start as usize..self.pos];
        match slice {
            b"let" => TokenKind::KwLet,
            b"var" => TokenKind::KwVar,
            b"const" => TokenKind::KwConst,
            b"fn" => TokenKind::KwFn,
            b"struct" => TokenKind::KwStruct,
            b"ref" => TokenKind::KwRef,
            b"enum" => TokenKind::KwEnum,
            b"interface" => TokenKind::KwInterface,
            b"match" => TokenKind::KwMatch,
            b"case" => TokenKind::KwCase,
            b"if" => TokenKind::KwIf,
            b"then" => TokenKind::KwThen,
            b"else" => TokenKind::KwElse,
            b"elif" | b"elseif" => TokenKind::KwElif,
            b"while" => TokenKind::KwWhile,
            b"for" => TokenKind::KwFor,
            b"in" => TokenKind::KwIn,
            b"do" => TokenKind::KwDo,
            b"end" => TokenKind::KwEnd,
            b"return" => TokenKind::KwReturn,
            b"break" => TokenKind::KwBreak,
            b"continue" => TokenKind::KwContinue,
            b"try" => TokenKind::KwTry,
            b"catch" => TokenKind::KwCatch,
            b"import" => TokenKind::KwImport,
            b"as" => TokenKind::KwAs,
            b"pub" => TokenKind::KwPub,
            b"weak" => TokenKind::KwWeak,
            b"inline" => TokenKind::KwInline,
            b"true" => TokenKind::KwTrue,
            b"false" => TokenKind::KwFalse,
            b"nil" => TokenKind::KwNil,
            b"and" => TokenKind::KwAnd,
            b"or" => TokenKind::KwOr,
            b"not" => TokenKind::KwNot,
            _ => {
                // Identifiers are strictly ASCII bytes, so UTF-8 conversion is infallible.
                let text = core::str::from_utf8(slice).unwrap_or("");
                TokenKind::Ident(self.interner.intern(text))
            }
        }
    }

    fn lex_number(&mut self, start: u32, first: u8, diags: &mut Diagnostics) -> TokenKind {
        if first == b'0' {
            match self.peek() {
                Some(b'x' | b'X') => {
                    self.pos += 1;
                    return self.lex_radix_int(start, 16, diags);
                }
                Some(b'b' | b'B') => {
                    self.pos += 1;
                    return self.lex_radix_int(start, 2, diags);
                }
                Some(b'o' | b'O') => {
                    self.pos += 1;
                    return self.lex_radix_int(start, 8, diags);
                }
                _ => {}
            }
        }

        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || b == b'_' {
                self.pos += 1;
            } else {
                break;
            }
        }

        let mut is_float = false;
        if self.peek() == Some(b'.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
            is_float = true;
            self.pos += 1;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() || b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() || b == b'_' {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        let raw = &self.src[start as usize..self.pos];
        let text = core::str::from_utf8(raw).unwrap_or("");
        if is_float {
            let clean: String = text.chars().filter(|&c| c != '_').collect();
            match clean.parse::<f64>() {
                Ok(val) => TokenKind::FloatLit(val),
                Err(_) => {
                    let span = Span::new(start, self.pos as u32);
                    diags.error(self.src, "E0003", "invalid float literal", span);
                    TokenKind::Error
                }
            }
        } else {
            let mut value: i64 = 0;
            for &b in raw {
                if b == b'_' {
                    continue;
                }
                let digit = i64::from(b - b'0');
                match value.checked_mul(10).and_then(|v| v.checked_add(digit)) {
                    Some(next) => value = next,
                    None => {
                        let span = Span::new(start, self.pos as u32);
                        diags.error(self.src, "E0004", "integer literal overflow", span);
                        return TokenKind::Error;
                    }
                }
            }
            TokenKind::IntLit(value)
        }
    }

    fn lex_radix_int(&mut self, start: u32, radix: u32, diags: &mut Diagnostics) -> TokenKind {
        let digits_start = self.pos;
        let mut value: i64 = 0;
        let mut has_digit = false;

        while let Some(b) = self.peek() {
            if b == b'_' {
                self.pos += 1;
                continue;
            }
            let Some(digit) = (b as char).to_digit(radix) else {
                break;
            };
            self.pos += 1;
            has_digit = true;
            match value.checked_mul(i64::from(radix)).and_then(|v| v.checked_add(i64::from(digit)))
            {
                Some(next) => value = next,
                None => {
                    let span = Span::new(start, self.pos as u32);
                    diags.error(self.src, "E0004", "integer literal overflow", span);
                    return TokenKind::Error;
                }
            }
        }

        if !has_digit || self.pos == digits_start {
            let span = Span::new(start, self.pos as u32);
            diags.error(self.src, "E0005", "expected digits after radix prefix", span);
            return TokenKind::Error;
        }

        TokenKind::IntLit(value)
    }

    fn lex_string(&mut self, start: u32, diags: &mut Diagnostics) -> TokenKind {
        let content_start = self.pos;
        let mut has_escape = false;

        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    let content_end = self.pos;
                    self.pos += 1;
                    if !has_escape {
                        let slice = &self.src[content_start..content_end];
                        let text = match core::str::from_utf8(slice) {
                            Ok(s) => s,
                            Err(_) => {
                                let span = Span::new(start, self.pos as u32);
                                diags.error(
                                    self.src,
                                    "E0006",
                                    "invalid UTF-8 in string literal",
                                    span,
                                );
                                return TokenKind::Error;
                            }
                        };
                        return TokenKind::StrLit(self.interner.intern(text));
                    }
                    let unescaped = match unescape_string(&self.src[content_start..content_end]) {
                        Ok(s) => s,
                        Err(msg) => {
                            let span = Span::new(start, self.pos as u32);
                            diags.error(self.src, "E0007", msg, span);
                            return TokenKind::Error;
                        }
                    };
                    return TokenKind::StrLit(self.interner.intern(&unescaped));
                }
                b'\\' => {
                    has_escape = true;
                    self.pos += 1;
                    if self.peek().is_some() {
                        self.pos += 1;
                    }
                }
                b'\n' => {
                    let span = Span::new(start, self.pos as u32);
                    diags.error(self.src, "E0008", "unterminated string literal", span);
                    return TokenKind::Error;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }

        let span = Span::new(start, self.pos as u32);
        diags.error(self.src, "E0008", "unterminated string literal", span);
        TokenKind::Error
    }
}

fn unescape_string(bytes: &[u8]) -> Result<String, &'static str> {
    let raw = core::str::from_utf8(bytes).map_err(|_| "invalid UTF-8 in string literal")?;
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('0') => out.push('\0'),
            Some(_) => return Err("unknown escape sequence"),
            None => return Err("unterminated escape sequence"),
        }
    }
    Ok(out)
}
