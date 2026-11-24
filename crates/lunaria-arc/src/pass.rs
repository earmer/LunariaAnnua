//! Full Nim `injectdestructors.nim`-style compile-time ARC optimization pass.
//!
//! Combines:
//! 1. `isCursor` zero-overhead read-only borrow detection
//! 2. `nfFirstWrite` first-initialization fast path
//! 3. `isLastReadImpl` loop-safe last-read `Sink`/`Move` conversion
//! 4. `wasMoved` zeroing & unconditional-move `Destroy` suppression
//! 5. `processScope` reverse-order destructor emission on `ScopeExit`, `Return`, and `EarlyExit`

use crate::cursor::find_cursors;
use crate::ir::{CfgFunction, CfgInstr, DefKind, Span, UseKind, VarId};
use crate::liveness::{is_first_write, is_last_read, reach_two_state};
use crate::ops::{AnnotatedInstr, ArcOp, ArcPlan, ArcStats};

struct PassCtx<'a> {
    func: &'a CfgFunction,
    cursors: Vec<VarId>,
    annotations: Vec<AnnotatedInstr>,
    moved_pcs: Vec<Vec<(usize, Span)>>,
    has_destroy: Vec<bool>,
    stats: ArcStats,
}

impl<'a> PassCtx<'a> {
    fn new(func: &'a CfgFunction) -> Self {
        let annotations = (0..func.instrs.len())
            .map(|pc| AnnotatedInstr {
                pc,
                before: Vec::new(),
                ops: Vec::new(),
                after: Vec::new(),
                is_first_write: false,
            })
            .collect();
        Self {
            func,
            cursors: find_cursors(func),
            annotations,
            moved_pcs: vec![Vec::new(); func.vars.len()],
            has_destroy: vec![false; func.vars.len()],
            stats: ArcStats::default(),
        }
    }

    fn emit_move_or_copy(&mut self, var: VarId, dst: Option<VarId>, pc: usize, span: Span) {
        let info = self.func.var_info(var);
        let can_move = !info.is_param || info.is_sink_param;
        if !self.cursors.contains(&var) && is_last_read(self.func, var, pc) && can_move {
            self.annotations[pc].ops.push(ArcOp::Sink {
                src: var,
                dst,
                span,
            });
            self.moved_pcs[var.index()].push((pc, span));
            self.stats.sinks += 1;
        } else {
            self.annotations[pc].ops.push(ArcOp::Copy {
                var,
                span,
            });
            self.stats.copies += 1;
        }
    }

    fn destroy_vars(
        &mut self,
        vars: &[(VarId, usize)],
        pc: usize,
        span: Span,
        skip_if_moved: Option<VarId>,
        to_after: bool,
    ) {
        for &(var, decl_pc) in vars.iter().rev() {
            let moved = &self.moved_pcs[var.index()];
            let suppressed = (skip_if_moved == Some(var) && moved.iter().any(|&(p, _)| p == pc))
                || !reach_two_state(self.func, var, decl_pc, true, pc, moved, true);
            if suppressed {
                self.stats.suppressed_destroys += 1;
            } else {
                let op = ArcOp::Destroy {
                    var,
                    span,
                };
                let target = if to_after {
                    &mut self.annotations[pc].after
                } else {
                    &mut self.annotations[pc].ops
                };
                target.push(op);
                self.has_destroy[var.index()] = true;
                self.stats.destroys += 1;
            }
        }
    }

    fn process_scopes(&mut self) {
        let root_vars: Vec<(VarId, usize)> = self
            .func
            .vars
            .iter()
            .filter(|v| {
                v.is_managed && v.is_param && v.is_sink_param && !self.cursors.contains(&v.id)
            })
            .map(|v| (v.id, 0))
            .collect();
        let mut scopes = vec![root_vars];

        for (pc, instr) in self.func.instrs.iter().enumerate() {
            match instr {
                CfgInstr::ScopeEnter {
                    ..
                } => scopes.push(Vec::new()),
                CfgInstr::Def {
                    dst,
                    kind: DefKind::Decl,
                    ..
                } => {
                    if self.func.var_info(*dst).is_managed
                        && !self.cursors.contains(dst)
                        && let Some(frame) = scopes.last_mut()
                        && !frame.iter().any(|(v, _)| v == dst)
                    {
                        frame.push((*dst, pc));
                    }
                }
                CfgInstr::ScopeExit {
                    span,
                } => {
                    if let Some(frame) = scopes.pop() {
                        self.destroy_vars(&frame, pc, *span, None, false);
                    }
                }
                CfgInstr::Return {
                    span,
                    ..
                }
                | CfgInstr::EarlyExit {
                    span,
                } => {
                    let (skip, to_after) = if let CfgInstr::Return {
                        value,
                        ..
                    } = instr
                    {
                        (*value, true)
                    } else {
                        (None, false)
                    };
                    for frame in scopes.iter().rev() {
                        self.destroy_vars(frame, pc, *span, skip, to_after);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Runs the complete compile-time ARC optimization pass on `func`.
#[must_use]
pub fn run_arc_pass(func: &CfgFunction) -> ArcPlan {
    let mut ctx = PassCtx::new(func);

    // Phase 1: Analyze Uses, Defs, and Returns (nfFirstWrite, isCursor, isLastReadImpl).
    for (pc, instr) in func.instrs.iter().enumerate() {
        match instr {
            CfgInstr::Use {
                var,
                kind: UseKind::Consume,
                span,
            } => {
                if func.var_info(*var).is_managed && !ctx.cursors.contains(var) {
                    ctx.emit_move_or_copy(*var, None, pc, *span);
                }
            }
            CfgInstr::Def {
                dst,
                src,
                span,
                ..
            } if func.var_info(*dst).is_managed => {
                if ctx.cursors.contains(dst) {
                    if let Some(s) = src {
                        ctx.annotations[pc].ops.push(ArcOp::CursorBorrow {
                            dst: *dst,
                            src: *s,
                            span: *span,
                        });
                        ctx.annotations[pc].is_first_write = true;
                        ctx.stats.cursor_borrows += 1;
                        ctx.stats.first_writes += 1;
                    }
                    continue;
                }

                let first_write = is_first_write(func, *dst, pc);
                ctx.annotations[pc].is_first_write = first_write;
                if first_write {
                    ctx.stats.first_writes += 1;
                } else {
                    ctx.annotations[pc].before.push(ArcOp::Destroy {
                        var: *dst,
                        span: *span,
                    });
                    ctx.has_destroy[dst.index()] = true;
                    ctx.stats.destroys += 1;
                }

                if let Some(s) = src
                    && func.var_info(*s).is_managed
                {
                    ctx.emit_move_or_copy(*s, Some(*dst), pc, *span);
                }
            }
            CfgInstr::Return {
                value: Some(ret_var),
                span,
            } if func.var_info(*ret_var).is_managed => {
                ctx.emit_move_or_copy(*ret_var, None, pc, *span);
            }
            _ => {}
        }
    }

    // Phase 2: `processScope` — reverse-order destructor emission on exits.
    ctx.process_scopes();

    // Phase 3: `wasMoved` zeroing for partially moved variables that still have a Destroy.
    for (var_idx, sink_list) in ctx.moved_pcs.iter().enumerate() {
        if sink_list.is_empty() || !ctx.has_destroy[var_idx] {
            continue;
        }
        let var = VarId(var_idx as u32);
        for &(sink_pc, span) in sink_list {
            ctx.annotations[sink_pc].after.push(ArcOp::WasMoved {
                var,
                span,
            });
            ctx.stats.was_moved += 1;
        }
    }

    ArcPlan {
        function_name: func.name.clone(),
        annotations: ctx.annotations,
        cursors: ctx.cursors,
        stats: ctx.stats,
    }
}
