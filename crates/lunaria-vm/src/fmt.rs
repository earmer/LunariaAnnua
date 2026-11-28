//! Zero-runtime-parsing `f"..."` string builder and compile-time packed [`FmtSpec`].

use std::fmt::Write as _;

/// `FmtPush` value kind tags.
pub const FMT_KIND_I64: u8 = 0;
pub const FMT_KIND_U64: u8 = 1;
pub const FMT_KIND_F64: u8 = 2;
pub const FMT_KIND_BOOL: u8 = 3;
pub const FMT_KIND_STR: u8 = 4;

/// `FmtSpec` alignment values (2 bits).
pub const FMT_ALIGN_DEFAULT: u8 = 0;
pub const FMT_ALIGN_LEFT: u8 = 1;
pub const FMT_ALIGN_RIGHT: u8 = 2;
pub const FMT_ALIGN_CENTER: u8 = 3;

/// `FmtSpec` integer base values (3 bits).
pub const FMT_BASE_DEC: u8 = 0;
pub const FMT_BASE_HEX_LOWER: u8 = 1;
pub const FMT_BASE_HEX_UPPER: u8 = 2;
pub const FMT_BASE_BIN: u8 = 3;
pub const FMT_BASE_OCT: u8 = 4;

/// Precision sentinel meaning "no explicit precision".
pub const FMT_NO_PRECISION: u8 = 0xFF;

/// Compile-time parsed format specifier packed into a single `u32` `aux` instruction word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FmtSpec {
    pub width: u8,
    pub precision: u8,
    pub fill: u8,
    pub align: u8,
    pub base: u8,
    pub zero_pad: bool,
    pub alternate: bool,
}

impl Default for FmtSpec {
    fn default() -> Self {
        Self {
            width: 0,
            precision: FMT_NO_PRECISION,
            fill: b' ',
            align: FMT_ALIGN_DEFAULT,
            base: FMT_BASE_DEC,
            zero_pad: false,
            alternate: false,
        }
    }
}

impl FmtSpec {
    /// Packs this specifier into a 32-bit `aux` word for `Opcode::FmtPush`.
    pub const fn pack(self) -> u32 {
        let fill = if self.fill == 0 {
            b' '
        } else {
            self.fill
        };
        (self.width as u32)
            | ((self.precision as u32) << 8)
            | ((fill as u32) << 16)
            | (((self.align & 0x03) as u32) << 24)
            | (((self.base & 0x07) as u32) << 26)
            | ((self.zero_pad as u32) << 29)
            | ((self.alternate as u32) << 30)
    }

    /// Unpacks a 32-bit `aux` word back into a [`FmtSpec`].
    pub const fn unpack(raw: u32) -> Self {
        let fill_raw = ((raw >> 16) & 0xFF) as u8;
        Self {
            width: (raw & 0xFF) as u8,
            precision: ((raw >> 8) & 0xFF) as u8,
            fill: if fill_raw == 0 {
                b' '
            } else {
                fill_raw
            },
            align: ((raw >> 24) & 0x03) as u8,
            base: ((raw >> 26) & 0x07) as u8,
            zero_pad: ((raw >> 29) & 1) != 0,
            alternate: ((raw >> 30) & 1) != 0,
        }
    }
}

/// Appends `text` to `out` applying `spec` width/fill/align/zero-pad rules.
/// `is_numeric` selects right-alignment by default (vs left-alignment for strings/bools).
fn push_aligned(
    out: &mut Vec<u8>,
    prefix: &str,
    body: &str,
    spec: FmtSpec,
    is_numeric: bool,
) -> Option<()> {
    let content_chars = prefix.chars().count() + body.chars().count();
    let width = usize::from(spec.width);
    let pad = width.saturating_sub(content_chars);
    let total_bytes = prefix.len() + body.len() + pad;
    out.try_reserve(total_bytes).ok()?;

    if pad == 0 {
        out.extend_from_slice(prefix.as_bytes());
        out.extend_from_slice(body.as_bytes());
        return Some(());
    }

    if spec.zero_pad && spec.align == FMT_ALIGN_DEFAULT && is_numeric {
        out.extend_from_slice(prefix.as_bytes());
        out.resize(out.len() + pad, b'0');
        out.extend_from_slice(body.as_bytes());
        return Some(());
    }

    let fill = spec.fill;
    let align = if spec.align == FMT_ALIGN_DEFAULT {
        if is_numeric {
            FMT_ALIGN_RIGHT
        } else {
            FMT_ALIGN_LEFT
        }
    } else {
        spec.align
    };

    match align {
        FMT_ALIGN_LEFT => {
            out.extend_from_slice(prefix.as_bytes());
            out.extend_from_slice(body.as_bytes());
            out.resize(out.len() + pad, fill);
        }
        FMT_ALIGN_RIGHT => {
            out.resize(out.len() + pad, fill);
            out.extend_from_slice(prefix.as_bytes());
            out.extend_from_slice(body.as_bytes());
        }
        _ => {
            let left = pad / 2;
            let right = pad - left;
            out.resize(out.len() + left, fill);
            out.extend_from_slice(prefix.as_bytes());
            out.extend_from_slice(body.as_bytes());
            out.resize(out.len() + right, fill);
        }
    }
    Some(())
}

/// Formats an `i64` into `out` according to `spec`.
pub fn fmt_i64(out: &mut Vec<u8>, v: i64, spec: FmtSpec) -> Option<()> {
    let (neg, mag) = if v < 0 && spec.base == FMT_BASE_DEC {
        (true, v.unsigned_abs())
    } else {
        (false, v as u64)
    };
    let mut prefix = String::new();
    if neg {
        prefix.push('-');
    }
    if spec.alternate {
        match spec.base {
            FMT_BASE_HEX_LOWER => prefix.push_str("0x"),
            FMT_BASE_HEX_UPPER => prefix.push_str("0X"),
            FMT_BASE_BIN => prefix.push_str("0b"),
            FMT_BASE_OCT => prefix.push_str("0o"),
            _ => {}
        }
    }
    let mut body = String::new();
    let _ = match spec.base {
        FMT_BASE_HEX_LOWER => write!(body, "{mag:x}"),
        FMT_BASE_HEX_UPPER => write!(body, "{mag:X}"),
        FMT_BASE_BIN => write!(body, "{mag:b}"),
        FMT_BASE_OCT => write!(body, "{mag:o}"),
        _ => write!(body, "{mag}"),
    };
    push_aligned(out, &prefix, &body, spec, true)
}

/// Formats a `u64` into `out` according to `spec`.
pub fn fmt_u64(out: &mut Vec<u8>, v: u64, spec: FmtSpec) -> Option<()> {
    let prefix = if spec.alternate {
        match spec.base {
            FMT_BASE_HEX_LOWER => "0x",
            FMT_BASE_HEX_UPPER => "0X",
            FMT_BASE_BIN => "0b",
            FMT_BASE_OCT => "0o",
            _ => "",
        }
    } else {
        ""
    };
    let mut body = String::new();
    let _ = match spec.base {
        FMT_BASE_HEX_LOWER => write!(body, "{v:x}"),
        FMT_BASE_HEX_UPPER => write!(body, "{v:X}"),
        FMT_BASE_BIN => write!(body, "{v:b}"),
        FMT_BASE_OCT => write!(body, "{v:o}"),
        _ => write!(body, "{v}"),
    };
    push_aligned(out, prefix, &body, spec, true)
}

/// Formats an `f64` into `out` according to `spec`.
pub fn fmt_f64(out: &mut Vec<u8>, v: f64, spec: FmtSpec) -> Option<()> {
    let (prefix, mag) = if v.is_sign_negative() && !v.is_nan() {
        ("-", -v)
    } else {
        ("", v)
    };
    let mut body = String::new();
    let _ = if spec.precision != FMT_NO_PRECISION {
        write!(body, "{mag:.prec$}", prec = usize::from(spec.precision))
    } else {
        write!(body, "{mag}")
    };
    push_aligned(out, prefix, &body, spec, true)
}

/// Formats a `bool` into `out` according to `spec`.
pub fn fmt_bool(out: &mut Vec<u8>, v: bool, spec: FmtSpec) -> Option<()> {
    push_aligned(
        out,
        "",
        if v {
            "true"
        } else {
            "false"
        },
        spec,
        false,
    )
}

/// Formats a `&str` into `out` according to `spec`.
pub fn fmt_str(out: &mut Vec<u8>, s: &str, spec: FmtSpec) -> Option<()> {
    if spec.width == 0 {
        out.try_reserve(s.len()).ok()?;
        out.extend_from_slice(s.as_bytes());
        return Some(());
    }
    push_aligned(out, "", s, spec, false)
}
