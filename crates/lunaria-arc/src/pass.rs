//! Full Nim `injectdestructors.nim`-style compile-time ARC optimization pass.
//!
//! Combines:
//! 1. `isCursor` zero-overhead read-only borrow detection
//! 2. `nfFirstWrite` first-initialization fast path
//! 3. `isLastReadImpl` loop-safe last-read `Sink`/`Move` conversion
//! 4. `wasMoved` zeroing & unconditional-move `Destroy` suppression
//! 5. `processScope` reverse-order destructor emission on `ScopeExit`, `Return`, and `EarlyExit`

use crate::cursor::find_cursors;
use crate::ir::{CfgFunction, CfgInstr, DefKind, UseKind, VarId};
use crate::liveness::{is_first_write, is_last_read};
use crate::ops::{AnnotatedInstr, ArcOp, ArcPlan, ArcStats};

/// Lexical scope frame tracking managed variables in declaration order.
#[derive(Debug, Default)]
struct ScopeFrame {
    vars: Vec<(VarId, usize)>,
}

/// Runs the complete compile-time ARC optimization pass on `func`.
#[must_use]
pub fn run_arc_pass(func: &CfgFunction) -> ArcPlan {
    let cursors = find_cursors(func);
    let len = func.instrs.len();

    let mut annotations: Vec<AnnotatedInstr> = (0..len)
        .map(|pc| AnnotatedInstr {
            pc,
            before: Vec::new(),
            ops: Vec::new(),
            after: Vec::new(),
            is_first_write: false,
        })
        .collect();

    // Track per-variable PCs where the variable is sunk/moved.
    let mut moved_pcs: Vec<Vec<usize>> = vec![Vec::new(); func.vars.len()];
    // Track per-variable whether a Destroy was emitted at any exit point.
    let mut has_destroy: Vec<bool> = vec![false; func.vars.len()];

    let mut stats = ArcStats::default();

    // Phase 1: Analyze Uses and Defs (nfFirstWrite, isCursor, isLastReadImpl -> Sink vs Copy).
    for (pc, instr) in func.instrs.iter().enumerate() {
        match instr {
            CfgInstr::Use {
                var,
                kind,
                span,
            } => {
                let info = func.var_info(*var);
                if !info.is_managed || cursors.contains(var) {
                    continue;
                }
                if matches!(kind, UseKind::Consume) {
                    if is_last_read(func, *var, pc) && can_move_var(func, *var) {
                        annotations[pc].ops.push(ArcOp::Sink {
                            src: *var,
                            dst: None,
                            span: *span,
                        });
                        moved_pcs[var.index()].push(pc);
                        stats.sinks += 1;
                    } else {
                        annotations[pc].ops.push(ArcOp::Copy {
                            var: *var,
                            span: *span,
                        });
                        stats.copies += 1;
                    }
                }
            }
            CfgInstr::Def {
                dst,
                src,
                kind: _,
                span,
            } => {
                let dst_info = func.var_info(*dst);
                if !dst_info.is_managed {
                    continue;
                }

                // Cursor binding: zero-overhead borrow, no RC_INC, no Destroy.
                if cursors.contains(dst) {
                    if let Some(s) = src {
                        annotations[pc].ops.push(ArcOp::CursorBorrow {
                            dst: *dst,
                            src: *s,
                            span: *span,
                        });
                        annotations[pc].is_first_write = true;
                        stats.cursor_borrows += 1;
                        stats.first_writes += 1;
                    }
                    continue;
                }

                // Rule 1: `nfFirstWrite` — skip Destroy(dst) on guaranteed first write.
                let first_write = is_first_write(func, *dst, pc);
                annotations[pc].is_first_write = first_write;
                if first_write {
                    stats.first_writes += 1;
                } else {
                    annotations[pc].before.push(ArcOp::Destroy {
                        var: *dst,
                        span: *span,
                    });
                    has_destroy[dst.index()] = true;
                    stats.destroys += 1;
                }

                // Rule 2: RHS source variable — Sink on last read, otherwise Copy.
                if let Some(s) = src {
                    let src_info = func.var_info(*s);
                    if src_info.is_managed {
                        if !cursors.contains(s)
                            && is_last_read(func, *s, pc)
                            && can_move_var(func, *s)
                        {
                            annotations[pc].ops.push(ArcOp::Sink {
                                src: *s,
                                dst: Some(*dst),
                                span: *span,
                            });
                            moved_pcs[s.index()].push(pc);
                            stats.sinks += 1;
                        } else {
                            annotations[pc].ops.push(ArcOp::Copy {
                                var: *s,
                                span: *span,
                            });
                            stats.copies += 1;
                        }
                    }
                }
            }
            CfgInstr::Return {
                value,
                span,
            } => {
                if let Some(ret_var) = value {
                    let info = func.var_info(*ret_var);
                    if info.is_managed {
                        if !cursors.contains(ret_var)
                            && is_last_read(func, *ret_var, pc)
                            && can_move_var(func, *ret_var)
                        {
                            annotations[pc].ops.push(ArcOp::Sink {
                                src: *ret_var,
                                dst: None,
                                span: *span,
                            });
                            moved_pcs[ret_var.index()].push(pc);
                            stats.sinks += 1;
                        } else {
                            annotations[pc].ops.push(ArcOp::Copy {
                                var: *ret_var,
                                span: *span,
                            });
                            stats.copies += 1;
                        }
                    }
                }
            }
            CfgInstr::Kill {
                ..
            }
            | CfgInstr::Goto {
                ..
            }
            | CfgInstr::Fork {
                ..
            }
            | CfgInstr::Loop {
                ..
            }
            | CfgInstr::EarlyExit {
                ..
            }
            | CfgInstr::ScopeEnter {
                ..
            }
            | CfgInstr::ScopeExit {
                ..
            } => {}
        }
    }

    // Phase 2: `processScope` — reverse-order destructor emission on ScopeExit, Return, EarlyExit.
    process_scopes(func, &cursors, &moved_pcs, &mut annotations, &mut has_destroy, &mut stats);

    // Phase 3: `wasMoved` zeroing — for any variable that was sunk AND still has a
    // reachable `Destroy` (e.g., moved on only one branch of an `if/else`), emit `WasMoved`
    // right after the `Sink` to prevent double-free.
    for (var_idx, sink_list) in moved_pcs.iter().enumerate() {
        if sink_list.is_empty() || !has_destroy[var_idx] {
            continue;
        }
        let var = VarId(var_idx as u32);
        for &sink_pc in sink_list {
            let span = instr_span(&func.instrs[sink_pc]);
            annotations[sink_pc].after.push(ArcOp::WasMoved {
                var,
                span,
            });
            stats.was_moved += 1;
        }
    }

    ArcPlan {
        function_name: func.name.clone(),
        annotations,
        cursors,
        stats,
    }
}

/// Returns `true` if `var` is owned by this function and therefore eligible to be moved/sunk.
/// Non-sink parameters are borrowed from the caller and must not be moved out of.
fn can_move_var(func: &CfgFunction, var: VarId) -> bool {
    let info = func.var_info(var);
    !info.is_param || info.is_sink_param
}

/// Emits reverse-order `Destroy` operations on `ScopeExit`, `Return`, and `EarlyExit`.
fn process_scopes(
    func: &CfgFunction,
    cursors: &[VarId],
    moved_pcs: &[Vec<usize>],
    annotations: &mut [AnnotatedInstr],
    has_destroy: &mut [bool],
    stats: &mut ArcStats,
) {
    // Implicit root frame for owned (`sink`) parameters.
    let mut root_frame = ScopeFrame::default();
    for info in &func.vars {
        if info.is_managed && info.is_param && info.is_sink_param && !cursors.contains(&info.id) {
            root_frame.vars.push((info.id, 0));
        }
    }
    let mut scopes = vec![root_frame];

    for (pc, instr) in func.instrs.iter().enumerate() {
        match instr {
            CfgInstr::ScopeEnter {
                ..
            } => {
                scopes.push(ScopeFrame::default());
            }
            CfgInstr::Def {
                dst,
                kind: DefKind::Decl,
                ..
            } => {
                let info = func.var_info(*dst);
                if info.is_managed
                    && !cursors.contains(dst)
                    && let Some(frame) = scopes.last_mut()
                    && !frame.vars.iter().any(|(v, _)| v == dst)
                {
                    frame.vars.push((*dst, pc));
                }
            }
            CfgInstr::ScopeExit {
                span,
            } => {
                if let Some(frame) = scopes.pop() {
                    for &(var, decl_pc) in frame.vars.iter().rev() {
                        if can_reach_live_at(func, var, decl_pc, pc, &moved_pcs[var.index()]) {
                            annotations[pc].ops.push(ArcOp::Destroy {
                                var,
                                span: *span,
                            });
                            has_destroy[var.index()] = true;
                            stats.destroys += 1;
                        } else {
                            stats.suppressed_destroys += 1;
                        }
                    }
                }
            }
            CfgInstr::Return {
                value,
                span,
            } => {
                for frame in scopes.iter().rev() {
                    for &(var, decl_pc) in frame.vars.iter().rev() {
                        // If this Return itself sunk `var`, do not destroy it.
                        if *value == Some(var) && moved_pcs[var.index()].contains(&pc) {
                            stats.suppressed_destroys += 1;
                            continue;
                        }
                        if can_reach_live_at(func, var, decl_pc, pc, &moved_pcs[var.index()]) {
                            annotations[pc].after.push(ArcOp::Destroy {
                                var,
                                span: *span,
                            });
                            has_destroy[var.index()] = true;
                            stats.destroys += 1;
                        } else {
                            stats.suppressed_destroys += 1;
                        }
                    }
                }
            }
            CfgInstr::EarlyExit {
                span,
            } => {
                for frame in scopes.iter().rev() {
                    for &(var, decl_pc) in frame.vars.iter().rev() {
                        if can_reach_live_at(func, var, decl_pc, pc, &moved_pcs[var.index()]) {
                            annotations[pc].ops.push(ArcOp::Destroy {
                                var,
                                span: *span,
                            });
                            has_destroy[var.index()] = true;
                            stats.destroys += 1;
                        } else {
                            stats.suppressed_destroys += 1;
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Forward 2-state reachability check: can execution reach `target_pc` from `decl_pc`
/// with `var` still holding a live (unmoved, unkilled) value?
fn can_reach_live_at(
    func: &CfgFunction,
    var: VarId,
    decl_pc: usize,
    target_pc: usize,
    var_moved_pcs: &[usize],
) -> bool {
    let len = func.instrs.len();
    if decl_pc >= len || target_pc >= len {
        return false;
    }

    let mut visited = vec![[false; 2]; len];
    let mut stack = vec![(decl_pc, true)];

    while let Some((pc, mut live)) = stack.pop() {
        if pc >= len {
            continue;
        }
        let state_idx = usize::from(live);
        if visited[pc][state_idx] {
            continue;
        }
        visited[pc][state_idx] = true;

        if pc == target_pc {
            if live {
                return true;
            }
            continue;
        }

        if var_moved_pcs.contains(&pc) {
            live = false;
        }

        match &func.instrs[pc] {
            CfgInstr::Def {
                dst,
                ..
            } => {
                if *dst == var {
                    live = true;
                }
                stack.push((pc + 1, live));
            }
            CfgInstr::Kill {
                var: k,
                ..
            } => {
                if *k == var {
                    live = false;
                }
                stack.push((pc + 1, live));
            }
            CfgInstr::Goto {
                target,
                ..
            } => {
                stack.push((*target, live));
            }
            CfgInstr::Fork {
                target,
                ..
            }
            | CfgInstr::Loop {
                target,
                ..
            } => {
                stack.push((*target, live));
                stack.push((pc + 1, live));
            }
            CfgInstr::Return {
                ..
            }
            | CfgInstr::EarlyExit {
                ..
            } => {}
            CfgInstr::Use {
                ..
            }
            | CfgInstr::ScopeEnter {
                ..
            }
            | CfgInstr::ScopeExit {
                ..
            } => {
                stack.push((pc + 1, live));
            }
        }
    }

    false
}

fn instr_span(instr: &CfgInstr) -> crate::ir::Span {
    match instr {
        CfgInstr::Use {
            span,
            ..
        }
        | CfgInstr::Def {
            span,
            ..
        }
        | CfgInstr::Kill {
            span,
            ..
        }
        | CfgInstr::Goto {
            span,
            ..
        }
        | CfgInstr::Fork {
            span,
            ..
        }
        | CfgInstr::Loop {
            span,
            ..
        }
        | CfgInstr::Return {
            span,
            ..
        }
        | CfgInstr::EarlyExit {
            span,
        }
        | CfgInstr::ScopeEnter {
            span,
        }
        | CfgInstr::ScopeExit {
            span,
        } => *span,
    }
}
