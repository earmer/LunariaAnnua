//! Linear Control-Flow Graph (CFG) intermediate representation for the ARC pass.
//!
//! Models Nim's `compiler/dfa.nim` linearized instruction array with explicit
//! lexical scope markers (`ScopeEnter` / `ScopeExit`) and early-exit edges.

/// Byte-offset source span for diagnostics and mapping emitted ARC ops back to source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    /// Creates a new source span `[start, end)`.
    #[must_use]
    pub const fn new(start: u32, end: u32) -> Self {
        Self {
            start,
            end,
        }
    }
}

/// Unique identifier for a variable slot within a function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VarId(pub u32);

impl VarId {
    /// Returns the zero-based array index of this variable.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Symbolic jump target resolved to a concrete PC by [`CfgBuilder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LabelId(pub u32);

/// Metadata describing a variable's ownership and mutability properties.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarInfo {
    pub id: VarId,
    pub name: String,
    /// `true` for ARC-managed heap reference types (`ref struct`, `[..]T`, `[K]V`, long `str`).
    /// `false` for pure value types (`struct`, primitives, `RID`, `weak ?T`) that need 0 ARC ops.
    pub is_managed: bool,
    /// `true` for `var` bindings; `false` for immutable `let` bindings and immutable params.
    pub is_mutable: bool,
    /// `true` if this variable is a function parameter (initialized on entry).
    pub is_param: bool,
    /// `true` if this parameter is a `sink` parameter (caller transfers ownership).
    pub is_sink_param: bool,
    /// Variables that may alias this variable's storage (conservative alias set).
    pub aliases: Vec<VarId>,
}

/// Classification of a `Def` instruction for `nfFirstWrite` analysis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefKind {
    /// First-time variable declaration (`let x = ...` or `var x = ...`).
    Decl,
    /// Assignment to the function's return slot.
    ReturnSlot,
    /// Reassignment to an already-declared variable (`x = ...`).
    Assign,
}

/// Classification of a `Use` instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseKind {
    /// Consuming use (e.g., passing to a `sink` parameter or storing into a container).
    /// Eligible for last-read `Sink`/`Move` conversion; otherwise requires `Copy`.
    Consume,
    /// Read-only / non-consuming borrow use (e.g., field read or non-sink call argument).
    Read,
}

/// A single instruction in the linearized CFG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CfgInstr {
    /// Reads `var` with the given [`UseKind`].
    Use {
        var: VarId,
        kind: UseKind,
        span: Span,
    },
    /// Defines or reassigns `dst`, optionally from a source variable `src`.
    /// When `src` is `None`, the right-hand side is a fresh rvalue / constructor.
    Def {
        dst: VarId,
        src: Option<VarId>,
        kind: DefKind,
        span: Span,
    },
    /// Explicitly terminates `var`'s lifetime (e.g., end of temporary or explicit drop).
    Kill {
        var: VarId,
        span: Span,
    },
    /// Unconditional jump to instruction index `target`.
    Goto {
        target: usize,
        span: Span,
    },
    /// Conditional branch: falls through to `pc + 1` AND may jump to `target`.
    Fork {
        target: usize,
        span: Span,
    },
    /// Loop back-edge jumping backward to loop header `target` (and exiting to `pc + 1`).
    Loop {
        target: usize,
        span: Span,
    },
    /// Function return, optionally returning `value`.
    Return {
        value: Option<VarId>,
        span: Span,
    },
    /// Error-propagation (`try expr`) or panic early exit from all active scopes.
    EarlyExit {
        span: Span,
    },
    /// Enters a new lexical scope.
    ScopeEnter {
        span: Span,
    },
    /// Exits the innermost lexical scope.
    ScopeExit {
        span: Span,
    },
}

impl CfgInstr {
    /// Returns `(primary_next_pc, optional_branch_pc)` for CFG traversal.
    pub(crate) fn next_pcs(&self, pc: usize) -> (Option<usize>, Option<usize>) {
        match self {
            Self::Goto {
                target,
                ..
            } => (Some(*target), None),
            Self::Fork {
                target,
                ..
            }
            | Self::Loop {
                target,
                ..
            } => (Some(pc + 1), Some(*target)),
            Self::Return {
                ..
            }
            | Self::EarlyExit {
                ..
            } => (None, None),
            _ => (Some(pc + 1), None),
        }
    }
}

/// A complete linearized CFG for a single function.
#[derive(Debug, Clone)]
pub struct CfgFunction {
    pub name: String,
    pub vars: Vec<VarInfo>,
    pub instrs: Vec<CfgInstr>,
}

impl CfgFunction {
    /// Returns metadata for `var`.
    #[must_use]
    pub fn var_info(&self, var: VarId) -> &VarInfo {
        &self.vars[var.index()]
    }

    /// Returns `true` if `a` and `b` are the same variable or may alias each other.
    #[must_use]
    pub fn may_alias(&self, a: VarId, b: VarId) -> bool {
        if a == b {
            return true;
        }
        self.vars[a.index()].aliases.contains(&b) || self.vars[b.index()].aliases.contains(&a)
    }
}

/// Pending jump patch recorded by [`CfgBuilder`] before label resolution.
#[derive(Debug, Clone, Copy)]
struct PendingPatch {
    instr_idx: usize,
    label: LabelId,
}

/// Ergonomic builder for constructing a [`CfgFunction`] with symbolic labels.
#[derive(Debug)]
pub struct CfgBuilder {
    name: String,
    vars: Vec<VarInfo>,
    instrs: Vec<CfgInstr>,
    labels: Vec<Option<usize>>,
    patches: Vec<PendingPatch>,
}

impl CfgBuilder {
    /// Creates a new CFG builder for a function named `name`.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            vars: Vec::new(),
            instrs: Vec::new(),
            labels: Vec::new(),
            patches: Vec::new(),
        }
    }

    /// Declares a local variable and returns its [`VarId`].
    pub fn add_local(
        &mut self,
        name: impl Into<String>,
        is_managed: bool,
        is_mutable: bool,
    ) -> VarId {
        self.add_var(name, is_managed, is_mutable, false, false)
    }

    /// Declares a function parameter and returns its [`VarId`].
    pub fn add_param(
        &mut self,
        name: impl Into<String>,
        is_managed: bool,
        is_mutable: bool,
        is_sink_param: bool,
    ) -> VarId {
        self.add_var(name, is_managed, is_mutable, true, is_sink_param)
    }

    fn add_var(
        &mut self,
        name: impl Into<String>,
        is_managed: bool,
        is_mutable: bool,
        is_param: bool,
        is_sink_param: bool,
    ) -> VarId {
        let id = VarId(self.vars.len() as u32);
        self.vars.push(VarInfo {
            id,
            name: name.into(),
            is_managed,
            is_mutable,
            is_param,
            is_sink_param,
            aliases: Vec::new(),
        });
        id
    }

    /// Records a symmetric may-alias relationship between two variables.
    pub fn add_alias(&mut self, a: VarId, b: VarId) {
        if a == b {
            return;
        }
        if !self.vars[a.index()].aliases.contains(&b) {
            self.vars[a.index()].aliases.push(b);
        }
        if !self.vars[b.index()].aliases.contains(&a) {
            self.vars[b.index()].aliases.push(a);
        }
    }

    /// Allocates an unbound symbolic label.
    pub fn create_label(&mut self) -> LabelId {
        let id = LabelId(self.labels.len() as u32);
        self.labels.push(None);
        id
    }

    /// Binds `label` to the current instruction offset.
    pub fn bind_label(&mut self, label: LabelId) {
        self.labels[label.0 as usize] = Some(self.instrs.len());
    }

    /// Emits a `Use` instruction.
    pub fn emit_use(&mut self, var: VarId, kind: UseKind, span: Span) -> usize {
        self.push_instr(CfgInstr::Use {
            var,
            kind,
            span,
        })
    }

    /// Emits a `Def` instruction.
    pub fn emit_def(&mut self, dst: VarId, src: Option<VarId>, kind: DefKind, span: Span) -> usize {
        self.push_instr(CfgInstr::Def {
            dst,
            src,
            kind,
            span,
        })
    }

    /// Emits a `Kill` instruction.
    pub fn emit_kill(&mut self, var: VarId, span: Span) -> usize {
        self.push_instr(CfgInstr::Kill {
            var,
            span,
        })
    }

    /// Emits an unconditional `Goto` to `label`.
    pub fn emit_goto(&mut self, label: LabelId, span: Span) -> usize {
        self.emit_jump(
            CfgInstr::Goto {
                target: 0,
                span,
            },
            label,
        )
    }

    /// Emits a conditional `Fork` to `label` (falls through to `pc + 1`).
    pub fn emit_fork(&mut self, label: LabelId, span: Span) -> usize {
        self.emit_jump(
            CfgInstr::Fork {
                target: 0,
                span,
            },
            label,
        )
    }

    /// Emits a `Loop` back-edge to `label` (and exits to `pc + 1`).
    pub fn emit_loop(&mut self, label: LabelId, span: Span) -> usize {
        self.emit_jump(
            CfgInstr::Loop {
                target: 0,
                span,
            },
            label,
        )
    }

    fn emit_jump(&mut self, instr: CfgInstr, label: LabelId) -> usize {
        let instr_idx = self.push_instr(instr);
        self.patches.push(PendingPatch {
            instr_idx,
            label,
        });
        instr_idx
    }

    /// Emits a `Return` instruction.
    pub fn emit_return(&mut self, value: Option<VarId>, span: Span) -> usize {
        self.push_instr(CfgInstr::Return {
            value,
            span,
        })
    }

    /// Emits an `EarlyExit` (`try` error propagation) instruction.
    pub fn emit_early_exit(&mut self, span: Span) -> usize {
        self.push_instr(CfgInstr::EarlyExit {
            span,
        })
    }

    /// Emits a `ScopeEnter` marker.
    pub fn emit_scope_enter(&mut self, span: Span) -> usize {
        self.push_instr(CfgInstr::ScopeEnter {
            span,
        })
    }

    /// Emits a `ScopeExit` marker.
    pub fn emit_scope_exit(&mut self, span: Span) -> usize {
        self.push_instr(CfgInstr::ScopeExit {
            span,
        })
    }

    /// Resolves all symbolic labels and finalizes the [`CfgFunction`].
    ///
    /// # Panics
    /// Panics if any referenced [`LabelId`] was never bound with [`CfgBuilder::bind_label`].
    #[must_use]
    pub fn build(mut self) -> CfgFunction {
        for patch in self.patches {
            let target = self.labels[patch.label.0 as usize]
                .expect("CfgBuilder: jump references an unbound label");
            match &mut self.instrs[patch.instr_idx] {
                CfgInstr::Goto {
                    target: t,
                    ..
                }
                | CfgInstr::Fork {
                    target: t,
                    ..
                }
                | CfgInstr::Loop {
                    target: t,
                    ..
                } => *t = target,
                _ => unreachable!("patch recorded for non-jump instruction"),
            }
        }
        CfgFunction {
            name: self.name,
            vars: self.vars,
            instrs: self.instrs,
        }
    }

    fn push_instr(&mut self, instr: CfgInstr) -> usize {
        let idx = self.instrs.len();
        self.instrs.push(instr);
        idx
    }
}
