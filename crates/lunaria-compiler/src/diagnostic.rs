//! Structured, compact JSON diagnostics for the Lunaria compiler.

use lunaria_syntax::{Diagnostic as SyntaxDiagnostic, Severity, Span, line_col_from_offset};
use serde::{Deserialize, Serialize};

/// A single compiler diagnostic with file path, source span, line/column, code, and message.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CompilerDiagnostic {
    pub file: String,
    pub severity: Severity,
    pub code: String,
    pub message: String,
    pub span: Span,
    pub line: u32,
    pub column: u32,
}

/// Collection of compiler diagnostics serializable to compact JSON.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CompilerDiagnostics {
    pub items: Vec<CompilerDiagnostic>,
}

impl CompilerDiagnostics {
    /// Creates an empty diagnostic collection.
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
        }
    }

    fn push(
        &mut self,
        severity: Severity,
        file: impl Into<String>,
        source: &[u8],
        code: impl Into<String>,
        message: impl Into<String>,
        span: Span,
    ) {
        let (line, column) = line_col_from_offset(source, span.start as usize);
        self.items.push(CompilerDiagnostic {
            file: file.into(),
            severity,
            code: code.into(),
            message: message.into(),
            span,
            line,
            column,
        });
    }

    /// Records an error diagnostic, computing 1-based `(line, column)` from `source`.
    pub fn error(
        &mut self,
        file: impl Into<String>,
        source: &[u8],
        code: impl Into<String>,
        message: impl Into<String>,
        span: Span,
    ) {
        self.push(Severity::Error, file, source, code, message, span);
    }

    /// Records a warning diagnostic, computing 1-based `(line, column)` from `source`.
    pub fn warning(
        &mut self,
        file: impl Into<String>,
        source: &[u8],
        code: impl Into<String>,
        message: impl Into<String>,
        span: Span,
    ) {
        self.push(Severity::Warning, file, source, code, message, span);
    }

    /// Appends all syntax diagnostics from a parsed file.
    pub fn extend_syntax(&mut self, file: &str, syntax_diags: &[SyntaxDiagnostic]) {
        for d in syntax_diags {
            self.items.push(CompilerDiagnostic {
                file: file.to_string(),
                severity: d.severity,
                code: d.code.clone(),
                message: d.message.clone(),
                span: d.span,
                line: d.line,
                column: d.column,
            });
        }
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
