//! Zero-overhead read-only borrow analysis (`isCursor`, from Nim `injectdestructors.nim:1490`).
//!
//! Identifies immutable local bindings (`let cursor = src`) that only perform
//! non-consuming reads while `src` remains unmodified and alive. Such cursors
//! compile to raw bit-copies (`CursorBorrow` / `FastAsgn`) with zero `RC_INC`
//! and zero `RC_DEC`.

use crate::ir::{CfgFunction, CfgInstr, DefKind, UseKind, VarId};
use crate::liveness::is_last_read;

/// Determines whether `var` qualifies as a zero-overhead read-only cursor.
#[must_use]
pub fn is_cursor(func: &CfgFunction, var: VarId) -> bool {
    let info = func.var_info(var);

    // Must be a managed, immutable local variable.
    if !info.is_managed || info.is_mutable || info.is_param {
        return false;
    }

    // Must have exactly one `Decl` definition initialized from another managed variable `src`.
    let mut def_site: Option<(usize, VarId)> = None;
    for (pc, instr) in func.instrs.iter().enumerate() {
        match instr {
            CfgInstr::Def {
                dst,
                src,
                kind,
                ..
            } if *dst == var => {
                if def_site.is_some() || !matches!(kind, DefKind::Decl) {
                    return false;
                }
                let Some(s) = src else {
                    return false;
                };
                if *s == var || !func.var_info(*s).is_managed {
                    return false;
                }
                def_site = Some((pc, *s));
            }
            // Cursor must never escape via assignment to another variable.
            CfgInstr::Def {
                src: Some(s),
                ..
            } if *s == var => {
                return false;
            }
            // Cursor must never be consumed/sunk.
            CfgInstr::Use {
                var: u,
                kind: UseKind::Consume,
                ..
            } if *u == var => {
                return false;
            }
            // Cursor must never be returned from the function.
            CfgInstr::Return {
                value: Some(v),
                ..
            } if *v == var => {
                return false;
            }
            _ => {}
        }
    }

    let Some((def_pc, src)) = def_site else {
        return false;
    };

    // Verify that `src` (and its aliases) are never invalidated while `var` is still live.
    !source_invalidated_while_live(func, var, src, def_pc)
}

/// Returns `true` if `src` (or any alias of `src`) can be overwritten, killed, or consumed
/// on any path reachable from `def_pc + 1` while `var` still has a future read.
fn source_invalidated_while_live(
    func: &CfgFunction,
    var: VarId,
    src: VarId,
    def_pc: usize,
) -> bool {
    let len = func.instrs.len();
    if def_pc + 1 >= len {
        return false;
    }

    let mut marked = vec![false; len];
    let mut stack = vec![def_pc + 1];

    while let Some(mut pc) = stack.pop() {
        while pc < len {
            if marked[pc] {
                break;
            }
            marked[pc] = true;

            match &func.instrs[pc] {
                CfgInstr::Def {
                    dst,
                    ..
                } => {
                    if func.may_alias(*dst, src) && !is_last_read(func, var, pc) {
                        return true;
                    }
                    pc += 1;
                }
                CfgInstr::Kill {
                    var: k,
                    ..
                } => {
                    if *k == var {
                        break;
                    }
                    if func.may_alias(*k, src) && !is_last_read(func, var, pc) {
                        return true;
                    }
                    pc += 1;
                }
                CfgInstr::Use {
                    var: u,
                    kind: UseKind::Consume,
                    ..
                } => {
                    if func.may_alias(*u, src) && !is_last_read(func, var, pc) {
                        return true;
                    }
                    pc += 1;
                }
                CfgInstr::Goto {
                    target,
                    ..
                } => {
                    pc = *target;
                }
                CfgInstr::Fork {
                    target,
                    ..
                }
                | CfgInstr::Loop {
                    target,
                    ..
                } => {
                    stack.push(*target);
                    pc += 1;
                }
                CfgInstr::Return {
                    ..
                }
                | CfgInstr::EarlyExit {
                    ..
                } => {
                    break;
                }
                CfgInstr::Use {
                    kind: UseKind::Read,
                    ..
                }
                | CfgInstr::ScopeEnter {
                    ..
                }
                | CfgInstr::ScopeExit {
                    ..
                } => {
                    pc += 1;
                }
            }
        }
    }

    false
}

/// Computes all cursor variables in `func`.
#[must_use]
pub fn find_cursors(func: &CfgFunction) -> Vec<VarId> {
    func.vars.iter().map(|v| v.id).filter(|&id| is_cursor(func, id)).collect()
}
