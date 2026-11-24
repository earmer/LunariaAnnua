use lasso::{Key, Rodeo, Spur};
use serde::{Deserialize, Serialize};

/// Byte offset range `[start, end)` in the source buffer.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    /// Creates a new span from byte offsets.
    #[inline]
    pub const fn new(start: u32, end: u32) -> Self {
        Self {
            start,
            end,
        }
    }

    /// Merges two spans into the smallest span covering both.
    #[inline]
    pub const fn merge(self, other: Self) -> Self {
        let start = if self.start < other.start {
            self.start
        } else {
            other.start
        };
        let end = if self.end > other.end {
            self.end
        } else {
            other.end
        };
        Self {
            start,
            end,
        }
    }

    /// Returns the byte length of the span.
    #[inline]
    pub const fn len(self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    /// Returns `true` if the span has zero length.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

/// 32-bit interned string identifier backed by `lasso::Spur`.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Symbol(u32);

impl Symbol {
    /// Converts a `lasso::Spur` into a `Symbol`.
    #[inline]
    pub fn from_spur(spur: Spur) -> Self {
        Self(spur.into_usize() as u32)
    }

    /// Converts this `Symbol` back into a `lasso::Spur`, if valid.
    #[inline]
    pub fn to_spur(self) -> Option<Spur> {
        Spur::try_from_usize(self.0 as usize)
    }

    /// Returns the raw `u32` representation for O(1) equality and indexing.
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self.0
    }
}

/// String interner wrapping `lasso::Rodeo`.
#[derive(Debug, Default)]
pub struct Interner {
    rodeo: Rodeo,
}

impl Interner {
    /// Creates a new empty interner.
    pub fn new() -> Self {
        Self {
            rodeo: Rodeo::default(),
        }
    }

    /// Interns `text` and returns its 32-bit `Symbol`.
    #[inline]
    pub fn intern(&mut self, text: &str) -> Symbol {
        Symbol::from_spur(self.rodeo.get_or_intern(text))
    }

    /// Looks up `text` without interning it.
    #[inline]
    pub fn get(&self, text: &str) -> Option<Symbol> {
        self.rodeo.get(text).map(Symbol::from_spur)
    }

    /// Resolves a `Symbol` back to its `&str` slice.
    #[inline]
    pub fn resolve(&self, sym: Symbol) -> &str {
        sym.to_spur().map(|spur| self.rodeo.resolve(&spur)).unwrap_or("")
    }

    /// Returns the number of interned strings.
    #[inline]
    pub fn len(&self) -> usize {
        self.rodeo.len()
    }

    /// Returns `true` if no strings have been interned.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rodeo.is_empty()
    }
}
