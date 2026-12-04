use lunaria_syntax::{FormatAlign, FormatKind, FormatSpec};

use super::value::Val;

/// Formats a runtime value according to `CORE_SEMANTICS.md` `[str.fmt]` 4-6.
pub fn format_val(val: &Val, spec: &FormatSpec) -> Result<String, String> {
    let (prefix, body, is_numeric) = match val {
        Val::Str(s) => {
            if spec.kind.is_some() || spec.alternate || spec.precision.is_some() {
                return Err("invalid format spec for str".to_string());
            }
            (String::new(), s.clone(), false)
        }
        Val::Bool(b) => {
            if spec.kind.is_some() || spec.alternate || spec.precision.is_some() {
                return Err("invalid format spec for bool".to_string());
            }
            let s = if *b {
                "true"
            } else {
                "false"
            };
            (String::new(), s.to_string(), false)
        }
        Val::I64(n) => {
            if spec.precision.is_some() {
                return Err("precision specifier invalid for integer".to_string());
            }
            format_int_signed(*n, spec)?
        }
        Val::U64(n) => {
            if spec.precision.is_some() {
                return Err("precision specifier invalid for integer".to_string());
            }
            format_int_unsigned(*n, spec)?
        }
        Val::F64(x) => {
            if spec.kind.is_some() || spec.alternate {
                return Err("radix/alternate specifier invalid for float".to_string());
            }
            format_float(*x, spec)
        }
        other => return Err(format!("cannot format value {other:?} in [CORE]")),
    };

    Ok(apply_padding(prefix, body, is_numeric, spec))
}

fn format_int_signed(n: i64, spec: &FormatSpec) -> Result<(String, String, bool), String> {
    if let Some(kind) = spec.kind {
        // Per [str.fmt] 6.1: negative i64 with non-decimal radix formats 64-bit unsigned pattern.
        let bits = n as u64;
        let prefix = radix_prefix(kind, spec.alternate).to_string();
        let body = format_radix(bits, kind);
        return Ok((prefix, body, true));
    }
    if spec.alternate {
        return Err("'#' requires a radix specifier".to_string());
    }
    if n < 0 {
        let abs = (n as i128).unsigned_abs();
        Ok(("-".to_string(), abs.to_string(), true))
    } else {
        Ok((String::new(), n.to_string(), true))
    }
}

fn format_int_unsigned(n: u64, spec: &FormatSpec) -> Result<(String, String, bool), String> {
    if let Some(kind) = spec.kind {
        let prefix = radix_prefix(kind, spec.alternate).to_string();
        let body = format_radix(n, kind);
        return Ok((prefix, body, true));
    }
    if spec.alternate {
        return Err("'#' requires a radix specifier".to_string());
    }
    Ok((String::new(), n.to_string(), true))
}

fn radix_prefix(kind: FormatKind, alternate: bool) -> &'static str {
    if !alternate {
        return "";
    }
    match kind {
        FormatKind::HexLower => "0x",
        FormatKind::HexUpper => "0X",
        FormatKind::Binary => "0b",
        FormatKind::Octal => "0o",
    }
}

fn format_radix(bits: u64, kind: FormatKind) -> String {
    match kind {
        FormatKind::HexLower => format!("{bits:x}"),
        FormatKind::HexUpper => format!("{bits:X}"),
        FormatKind::Binary => format!("{bits:b}"),
        FormatKind::Octal => format!("{bits:o}"),
    }
}

fn format_float(x: f64, spec: &FormatSpec) -> (String, String, bool) {
    if x.is_nan() {
        return (String::new(), "NaN".to_string(), true);
    }
    let neg = x.is_sign_negative();
    let mag = x.abs();
    let prefix = if neg {
        "-".to_string()
    } else {
        String::new()
    };
    let body = if let Some(p) = spec.precision {
        let prec = (p as usize).min(254);
        format!("{mag:.prec$}")
    } else {
        format!("{mag}")
    };
    (prefix, body, true)
}

fn apply_padding(prefix: String, body: String, is_numeric: bool, spec: &FormatSpec) -> String {
    let width = spec.width.map(|w| (w as usize).min(255)).unwrap_or(0);
    let content_len = prefix.len() + body.len();
    if content_len >= width {
        return format!("{prefix}{body}");
    }
    let pad = width - content_len;

    // [str.fmt] 6.3: With '0', default alignment, and numeric value, insert '0' between prefix and body.
    if spec.zero_pad && spec.align.is_none() && is_numeric {
        let mut out = String::with_capacity(width);
        out.push_str(&prefix);
        for _ in 0..pad {
            out.push('0');
        }
        out.push_str(&body);
        return out;
    }

    let fill = match spec.fill {
        Some(c) if c.is_ascii() => c,
        _ => ' ',
    };
    let align = spec.align.unwrap_or(if is_numeric {
        FormatAlign::Right
    } else {
        FormatAlign::Left
    });

    let mut out = String::with_capacity(width);
    match align {
        FormatAlign::Left => {
            out.push_str(&prefix);
            out.push_str(&body);
            for _ in 0..pad {
                out.push(fill);
            }
        }
        FormatAlign::Right => {
            for _ in 0..pad {
                out.push(fill);
            }
            out.push_str(&prefix);
            out.push_str(&body);
        }
        FormatAlign::Center => {
            let left = pad / 2;
            let right = pad - left;
            for _ in 0..left {
                out.push(fill);
            }
            out.push_str(&prefix);
            out.push_str(&body);
            for _ in 0..right {
                out.push(fill);
            }
        }
    }
    out
}
