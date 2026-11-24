use serde::{Deserialize, Serialize};

use crate::span::Span;

/// Diagnostic severity level.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

/// Compact, JSON-serializable syntax diagnostic for AI Agent self-healing and IDE reporting.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: String,
    pub message: String,
    pub span: Span,
    pub line: u32,
    pub column: u32,
}

/// Collection of diagnostics produced during lexing and parsing.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Diagnostics {
    pub items: Vec<Diagnostic>,
}

impl Diagnostics {
    /// Creates an empty diagnostic collection.
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
        }
    }

    /// Pushes an error diagnostic, computing 1-based line and column from `source`.
    pub fn error(
        &mut self,
        source: &[u8],
        code: impl Into<String>,
        message: impl Into<String>,
        span: Span,
    ) {
        let (line, column) = line_col_from_offset(source, span.start as usize);
        self.items.push(Diagnostic {
            severity: Severity::Error,
            code: code.into(),
            message: message.into(),
            span,
            line,
            column,
        });
    }

    /// Pushes a warning diagnostic, computing 1-based line and column from `source`.
    pub fn warning(
        &mut self,
        source: &[u8],
        code: impl Into<String>,
        message: impl Into<String>,
        span: Span,
    ) {
        let (line, column) = line_col_from_offset(source, span.start as usize);
        self.items.push(Diagnostic {
            severity: Severity::Warning,
            code: code.into(),
            message: message.into(),
            span,
            line,
            column,
        });
    }

    /// Returns `true` if any error diagnostics were recorded.
    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.severity == Severity::Error)
    }

    /// Returns `true` if no diagnostics were recorded.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Returns the number of diagnostics.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Serializes diagnostics to a compact JSON string.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Serializes diagnostics to a pretty-printed JSON string.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Computes 1-based `(line, column)` for a byte offset in `source`.
pub fn line_col_from_offset(source: &[u8], offset: usize) -> (u32, u32) {
    let clamped = offset.min(source.len());
    let mut line = 1u32;
    let mut col = 1u32;
    for &b in &source[..clamped] {
        if b == b'\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}
