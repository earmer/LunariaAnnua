//! Emitted ARC operations and optimization plan produced by the ARC pass.

use crate::ir::{Span, VarId};

/// Low-level ARC operation emitted by the compile-time pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArcOp {
    /// Increment reference count (`RC_INC`) to copy `var`.
    Copy {
        var: VarId,
        span: Span,
    },
    /// Zero-cost ownership transfer (`=sink` / `MOV` without `RC_INC`).
    Sink {
        src: VarId,
        dst: Option<VarId>,
        span: Span,
    },
    /// Decrement reference count (`RC_DEC`) and destroy if zero.
    Destroy {
        var: VarId,
        span: Span,
    },
    /// Zero out `var`'s slot (`=wasMoved(var)` / `LOAD_IMM var, 0`) so a later
    /// conditional scope-exit `Destroy(var)` becomes a no-op.
    WasMoved {
        var: VarId,
        span: Span,
    },
    /// Zero-overhead cursor borrow (`FastAsgn` with no `RC_INC` and no `Destroy`).
    CursorBorrow {
        dst: VarId,
        src: VarId,
        span: Span,
    },
}

/// Summary counters for verifying ARC elision effectiveness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ArcStats {
    pub copies: usize,
    pub sinks: usize,
    pub destroys: usize,
    pub was_moved: usize,
    pub cursor_borrows: usize,
    pub first_writes: usize,
    pub suppressed_destroys: usize,
}

/// ARC operations attached to a single CFG instruction index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnotatedInstr {
    /// Index into `CfgFunction::instrs`.
    pub pc: usize,
    /// ARC operations to execute *before* the instruction (e.g., `Destroy` old value on reassignment).
    pub before: Vec<ArcOp>,
    /// ARC operations to execute *at / replacing* the instruction (e.g., `Sink`, `Copy`, `CursorBorrow`, scope-exit `Destroy`).
    pub ops: Vec<ArcOp>,
    /// ARC operations to execute *after* the instruction (e.g., `WasMoved` zeroing).
    pub after: Vec<ArcOp>,
    /// `true` if this instruction is a `Def` classified as `nfFirstWrite`.
    pub is_first_write: bool,
}

/// Complete output of running the ARC pass on a [`crate::ir::CfgFunction`].
#[derive(Debug, Clone)]
pub struct ArcPlan {
    pub function_name: String,
    /// Per-instruction annotations, indexed 1-to-1 with `CfgFunction::instrs`.
    pub annotations: Vec<AnnotatedInstr>,
    /// Set of variables proven to be zero-overhead read-only cursors (`isCursor`).
    pub cursors: Vec<VarId>,
    /// Aggregate statistics across the function.
    pub stats: ArcStats,
}

impl ArcPlan {
    /// Returns all emitted [`ArcOp`]s flattened in execution order (`before`, `ops`, `after`).
    #[must_use]
    pub fn all_ops(&self) -> Vec<&ArcOp> {
        let mut out = Vec::new();
        for ann in &self.annotations {
            out.extend(ann.before.iter());
            out.extend(ann.ops.iter());
            out.extend(ann.after.iter());
        }
        out
    }

    /// Returns `true` if `var` was classified as a zero-overhead cursor.
    #[must_use]
    pub fn is_cursor(&self, var: VarId) -> bool {
        self.cursors.contains(&var)
    }
}
