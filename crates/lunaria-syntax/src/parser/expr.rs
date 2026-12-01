use super::Parser;
use crate::ast::{AstId, AstNode, FormatAlign, FormatKind, FormatSpec};
use crate::lexer::unescape_string;
use crate::span::Span;
use crate::token::{TokenKind, UnaryOp};

impl<'a> Parser<'a> {
    /// Parses a full expression with trailing `do ... end` blocks enabled.
    #[inline]
    pub fn parse_expr(&mut self) -> AstId {
        self.parse_binary_expr(true, 0)
    }

    /// Odin-style single-pass binary expression parser with `allow_trailing_do` disambiguation.
    pub fn parse_binary_expr(&mut self, allow_trailing_do: bool, min_prec: u8) -> AstId {
        self.depth += 1;
        if self.depth > super::MAX_RECURSION_DEPTH {
            let start = self.curr.span;
            self.error_code("E1063");
            self.depth -= 1;
            return self.alloc_from(start, AstNode::Error);
        }
        let mut lhs = self.parse_unary_expr(allow_trailing_do);
        while let Some((op, prec)) = self.curr.kind.binary_op() {
            if prec < min_prec
                || (self.curr.kind == TokenKind::Pipe && self.peek().kind == TokenKind::KwThen)
            {
                break;
            }
            self.advance();
            let rhs = self.parse_binary_expr(false, prec + 1);
            lhs = self.alloc_merged(
                self.arena.span(lhs),
                rhs,
                AstNode::Binary {
                    op,
                    lhs,
                    rhs,
                },
            );
        }
        if min_prec == 0 && self.curr.kind == TokenKind::KwCatch {
            lhs = self.parse_catch_tail(lhs);
        }
        self.depth -= 1;
        lhs
    }

    fn parse_catch_tail(&mut self, expr: AstId) -> AstId {
        let start = self.arena.span(expr);
        self.advance();
        let binding = if self.eat(TokenKind::Pipe) {
            let sym = self.expect_ident("E1034").map(|(s, _)| s);
            self.expect(TokenKind::Pipe, "E1035");
            sym
        } else {
            None
        };
        let handler = if binding.is_none()
            && !matches!(self.curr.kind, TokenKind::KwDo | TokenKind::LBrace)
        {
            self.parse_binary_expr(true, 0)
        } else {
            self.expect(TokenKind::KwDo, "E1061");
            self.parse_block_until_end()
        };
        self.alloc_merged(
            start,
            handler,
            AstNode::Catch {
                expr,
                binding,
                handler,
            },
        )
    }

    fn parse_unary_expr(&mut self, allow_trailing_do: bool) -> AstId {
        let start = self.curr.span;
        let unary_op = match self.curr.kind {
            TokenKind::Minus => Some(UnaryOp::Neg),
            TokenKind::Bang | TokenKind::KwNot => Some(UnaryOp::Not),
            TokenKind::Tilde => Some(UnaryOp::BitNot),
            _ => None,
        };
        if let Some(op) = unary_op {
            self.advance();
            let operand = self.parse_unary_expr(allow_trailing_do);
            return self.alloc_merged(
                start,
                operand,
                AstNode::Unary {
                    op,
                    operand,
                },
            );
        }
        if self.eat(TokenKind::KwTry) {
            let expr = self.parse_unary_expr(allow_trailing_do);
            return self.alloc_merged(
                start,
                expr,
                AstNode::Try {
                    expr,
                },
            );
        }
        self.parse_postfix_expr(allow_trailing_do)
    }

    fn parse_postfix_expr(&mut self, allow_trailing_do: bool) -> AstId {
        let mut lhs = self.parse_primary_expr();
        loop {
            let lhs_span = self.arena.span(lhs);
            match self.curr.kind {
                TokenKind::LParen => lhs = self.parse_call_expr(lhs),
                TokenKind::Dot => {
                    self.advance();
                    let Some((field, _)) = self.expect_ident("E1036") else {
                        break;
                    };
                    lhs = self.alloc_from(
                        lhs_span,
                        AstNode::FieldAccess {
                            object: lhs,
                            field,
                        },
                    );
                }
                TokenKind::LBracket => {
                    self.advance();
                    let index = if self.eat(TokenKind::DotDot) {
                        self.arena.alloc(AstNode::FullRange, self.prev_span)
                    } else {
                        self.parse_expr()
                    };
                    self.expect(TokenKind::RBracket, "E1037");
                    lhs = self.alloc_from(
                        lhs_span,
                        AstNode::Index {
                            object: lhs,
                            index,
                        },
                    );
                }
                TokenKind::KwAs => {
                    self.advance();
                    let ty = self.parse_type();
                    lhs = self.alloc_merged(
                        lhs_span,
                        ty,
                        AstNode::Cast {
                            expr: lhs,
                            ty,
                        },
                    );
                }
                TokenKind::LBrace => lhs = self.parse_struct_lit(Some(lhs)),
                TokenKind::KwDo if allow_trailing_do => {
                    self.advance();
                    let block = self.parse_block_until_end();
                    lhs = self.alloc_merged(
                        lhs_span,
                        block,
                        AstNode::TrailingBlock {
                            expr: lhs,
                            block,
                        },
                    );
                }
                _ => break,
            }
        }
        lhs
    }

    fn parse_call_expr(&mut self, callee: AstId) -> AstId {
        let start = self.arena.span(callee);
        self.advance();
        let args = self.parse_comma_list(TokenKind::RParen, "E1038", |p| {
            let arg_start = p.curr.span;
            let name = if let TokenKind::Ident(sym) = p.curr.kind
                && p.peek().kind == TokenKind::Eq
            {
                p.advance();
                p.advance();
                Some(sym)
            } else {
                None
            };
            let value = p.parse_expr();
            Some(p.alloc_merged(
                arg_start,
                value,
                AstNode::CallArg {
                    name,
                    value,
                },
            ))
        });
        self.alloc_from(
            start,
            AstNode::Call {
                callee,
                args,
                trailing_block: None,
            },
        )
    }

    fn parse_struct_lit(&mut self, ty: Option<AstId>) -> AstId {
        let start = ty.map_or(self.curr.span, |id| self.arena.span(id));
        self.advance();
        let fields = self.parse_comma_list(TokenKind::RBrace, "E1040", |p| {
            let f_start = p.curr.span;
            let (name, _) = p.expect_ident("E1039")?;
            let value = if p.eat(TokenKind::Eq) {
                p.parse_expr()
            } else {
                p.arena.alloc(AstNode::Ident(name), f_start)
            };
            Some(p.alloc_merged(
                f_start,
                value,
                AstNode::StructLitField {
                    name,
                    value,
                },
            ))
        });
        self.alloc_from(
            start,
            AstNode::StructLit {
                ty,
                fields,
            },
        )
    }

    fn parse_brace_lit(&mut self) -> AstId {
        let start = self.curr.span;
        if matches!(self.peek().kind, TokenKind::Ident(_)) {
            return self.parse_struct_lit(None);
        }
        self.advance();
        let entries = self.parse_comma_list(TokenKind::RBrace, "E1042", |p| {
            let e_start = p.curr.span;
            let key = p.parse_expr();
            p.expect(TokenKind::Eq, "E1041");
            let value = p.parse_expr();
            Some(p.alloc_merged(
                e_start,
                value,
                AstNode::MapEntry {
                    key,
                    value,
                },
            ))
        });
        self.alloc_from(
            start,
            AstNode::MapLit {
                entries,
            },
        )
    }

    fn parse_primary_expr(&mut self) -> AstId {
        let tok = self.curr;
        let simple = match tok.kind {
            TokenKind::IntLit(v) => Some(AstNode::IntLit(v)),
            TokenKind::FloatLit(v) => Some(AstNode::FloatLit(v)),
            TokenKind::StrLit(s) => Some(AstNode::StrLit(s)),
            TokenKind::KwTrue => Some(AstNode::BoolLit(true)),
            TokenKind::KwFalse => Some(AstNode::BoolLit(false)),
            TokenKind::KwNil => Some(AstNode::NilLit),
            TokenKind::Ident(sym) => Some(AstNode::Ident(sym)),
            _ => None,
        };
        if let Some(node) = simple {
            self.advance();
            return self.arena.alloc(node, tok.span);
        }
        match tok.kind {
            TokenKind::FStrLit => {
                self.advance();
                self.parse_fstring(tok.span)
            }
            TokenKind::KwWeak => {
                self.advance();
                let sym = self.lexer.interner_mut().intern("weak");
                self.arena.alloc(AstNode::Ident(sym), tok.span)
            }
            TokenKind::Dot => {
                self.advance();
                if let Some((name, _)) = self.expect_ident("E1062") {
                    self.alloc_from(
                        tok.span,
                        AstNode::EnumShorthand {
                            name,
                        },
                    )
                } else {
                    self.arena.alloc(AstNode::Error, tok.span)
                }
            }
            TokenKind::LParen => {
                self.advance();
                let expr = self.parse_expr();
                self.expect(TokenKind::RParen, "E1043");
                expr
            }
            TokenKind::LBracket => {
                self.advance();
                let elems =
                    self.parse_comma_list(TokenKind::RBracket, "E1044", |p| Some(p.parse_expr()));
                self.alloc_from(
                    tok.span,
                    AstNode::ArrayLit {
                        elems,
                    },
                )
            }
            TokenKind::LBrace => self.parse_brace_lit(),
            TokenKind::KwIf => self.parse_if_expr(),
            TokenKind::KwMatch => self.parse_match_expr(),
            TokenKind::KwFn => self.parse_fn_closure(),
            TokenKind::Pipe | TokenKind::PipePipe => self.parse_pipe_closure(),
            _ => {
                self.error_code("E1045");
                self.advance();
                self.arena.alloc(AstNode::Error, tok.span)
            }
        }
    }

    fn parse_sub_expr(&mut self, start: usize, end: usize) -> AstId {
        let full_src = self.lexer.source();
        let (old_src, old_pos) = self.lexer.swap_range(&full_src[..end], start);
        let old_curr = self.curr;
        let old_peeked = self.peeked;
        let old_prev = self.prev_span;

        self.curr = self.lexer.next_token(&mut self.diagnostics);
        self.peeked = None;
        let expr = self.parse_expr();
        if self.curr.kind != TokenKind::Eof {
            let span = self.curr.span;
            self.diagnostics.error(
                full_src,
                "E1067",
                "unexpected trailing tokens in format expression",
                span,
            );
        }

        self.lexer.swap_range(old_src, old_pos);
        self.curr = old_curr;
        self.peeked = old_peeked;
        self.prev_span = old_prev;
        expr
    }

    fn parse_fstring(&mut self, tok_span: Span) -> AstId {
        let full_src = self.lexer.source();
        let body_start = tok_span.start as usize + 2; // skip f"
        let body_end = tok_span.end as usize - 1; // skip closing "
        let mut parts: Vec<AstId> = Vec::new();
        let mut lit_buf: Vec<u8> = Vec::new();
        let mut lit_start = body_start;
        let mut i = body_start;

        let flush_lit = |parser: &mut Self,
                         parts: &mut Vec<AstId>,
                         lit_buf: &mut Vec<u8>,
                         start: usize,
                         end: usize| {
            if lit_buf.is_empty() {
                return;
            }
            let span = Span::new(start as u32, end as u32);
            match unescape_string(lit_buf) {
                Ok(s) => {
                    let sym = parser.lexer.interner_mut().intern(&s);
                    parts.push(parser.arena.alloc(AstNode::StrLit(sym), span));
                }
                Err(msg) => {
                    parser.diagnostics.error(full_src, "E0007", msg, span);
                }
            }
            lit_buf.clear();
        };

        while i < body_end {
            match full_src[i] {
                b'\\' => {
                    lit_buf.push(b'\\');
                    i += 1;
                    if i < body_end {
                        lit_buf.push(full_src[i]);
                        i += 1;
                    }
                }
                b'{' => {
                    if i + 1 < body_end && full_src[i + 1] == b'{' {
                        lit_buf.push(b'{');
                        i += 2;
                        continue;
                    }
                    flush_lit(self, &mut parts, &mut lit_buf, lit_start, i);
                    let interp_open = i;
                    i += 1;
                    let expr_start = i;
                    let mut depth = 1usize;
                    let mut in_str = false;
                    let mut colon_pos: Option<usize> = None;
                    let mut paren_depth = 0usize;
                    let mut bracket_depth = 0usize;
                    while i < body_end && depth > 0 {
                        let b = full_src[i];
                        if in_str {
                            if b == b'\\' {
                                i += 2;
                                continue;
                            }
                            if b == b'"' {
                                in_str = false;
                            }
                            i += 1;
                            continue;
                        }
                        match b {
                            b'"' => in_str = true,
                            b'{' => depth += 1,
                            b'}' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            b'(' => paren_depth += 1,
                            b')' => paren_depth = paren_depth.saturating_sub(1),
                            b'[' => bracket_depth += 1,
                            b']' => bracket_depth = bracket_depth.saturating_sub(1),
                            b':' if depth == 1
                                && paren_depth == 0
                                && bracket_depth == 0
                                && colon_pos.is_none() =>
                            {
                                colon_pos = Some(i);
                            }
                            _ => {}
                        }
                        i += 1;
                    }
                    if depth != 0 {
                        self.diagnostics.error(
                            full_src,
                            "E1065",
                            "unclosed `{` in format string",
                            Span::new(interp_open as u32, body_end as u32),
                        );
                        break;
                    }
                    let interp_close = i;
                    i += 1; // skip '}'
                    let (expr_end, spec) = if let Some(cpos) = colon_pos {
                        let spec_bytes = &full_src[cpos + 1..interp_close];
                        let spec_span = Span::new((cpos + 1) as u32, interp_close as u32);
                        let spec = match core::str::from_utf8(spec_bytes)
                            .ok()
                            .and_then(|s| parse_format_spec(s).ok())
                        {
                            Some(sp) => sp,
                            None => {
                                self.diagnostics.error(
                                    full_src,
                                    "E1067",
                                    "invalid format specifier in format string",
                                    spec_span,
                                );
                                FormatSpec::default()
                            }
                        };
                        (cpos, spec)
                    } else {
                        (interp_close, FormatSpec::default())
                    };
                    let trimmed =
                        full_src[expr_start..expr_end].iter().any(|b| !b.is_ascii_whitespace());
                    let part_span = Span::new(interp_open as u32, (interp_close + 1) as u32);
                    if !trimmed {
                        self.diagnostics.error(
                            full_src,
                            "E1066",
                            "empty interpolation expression in format string",
                            part_span,
                        );
                    } else {
                        let expr = self.parse_sub_expr(expr_start, expr_end);
                        parts.push(self.arena.alloc(
                            AstNode::FormatPart {
                                expr,
                                spec,
                            },
                            part_span,
                        ));
                    }
                    lit_start = i;
                }
                b'}' => {
                    if i + 1 < body_end && full_src[i + 1] == b'}' {
                        lit_buf.push(b'}');
                        i += 2;
                    } else {
                        self.diagnostics.error(
                            full_src,
                            "E1064",
                            "unmatched `}` in format string (use `}}` for a literal brace)",
                            Span::new(i as u32, (i + 1) as u32),
                        );
                        i += 1;
                    }
                }
                b => {
                    lit_buf.push(b);
                    i += 1;
                }
            }
        }
        flush_lit(self, &mut parts, &mut lit_buf, lit_start, body_end);
        let range = self.arena.alloc_list(&parts);
        self.arena.alloc(
            AstNode::FormatStr {
                parts: range,
            },
            tok_span,
        )
    }
}

fn parse_align(c: char) -> Option<FormatAlign> {
    match c {
        '<' => Some(FormatAlign::Left),
        '>' => Some(FormatAlign::Right),
        '^' => Some(FormatAlign::Center),
        _ => None,
    }
}

fn parse_format_spec(raw: &str) -> Result<FormatSpec, &'static str> {
    let mut spec = FormatSpec::default();
    let chars: Vec<char> = raw.chars().collect();
    let mut idx = 0;

    // Optional [fill]align
    if idx + 1 < chars.len()
        && let Some(align) = parse_align(chars[idx + 1])
    {
        spec.fill = Some(chars[idx]);
        spec.align = Some(align);
        idx += 2;
    } else if idx < chars.len()
        && let Some(align) = parse_align(chars[idx])
    {
        spec.align = Some(align);
        idx += 1;
    }

    // Optional '#'
    if idx < chars.len() && chars[idx] == '#' {
        spec.alternate = true;
        idx += 1;
    }

    // Optional '0' zero-pad
    if idx < chars.len() && chars[idx] == '0' {
        spec.zero_pad = true;
        idx += 1;
    }

    // Optional width
    let width_start = idx;
    while idx < chars.len() && chars[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx > width_start {
        let s: String = chars[width_start..idx].iter().collect();
        spec.width = Some(s.parse::<u16>().map_err(|_| "format width overflow")?);
    }

    // Optional '.precision'
    if idx < chars.len() && chars[idx] == '.' {
        idx += 1;
        let prec_start = idx;
        while idx < chars.len() && chars[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == prec_start {
            return Err("expected precision digits after `.`");
        }
        let s: String = chars[prec_start..idx].iter().collect();
        spec.precision = Some(s.parse::<u16>().map_err(|_| "format precision overflow")?);
    }

    // Optional type specifier
    if idx < chars.len() {
        spec.kind = Some(match chars[idx] {
            'x' => FormatKind::HexLower,
            'X' => FormatKind::HexUpper,
            'b' => FormatKind::Binary,
            'o' => FormatKind::Octal,
            _ => return Err("unknown format type specifier"),
        });
        idx += 1;
    }

    if idx != chars.len() {
        return Err("unexpected trailing characters in format specifier");
    }
    Ok(spec)
}
