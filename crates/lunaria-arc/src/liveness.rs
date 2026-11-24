//! Dataflow liveness analyses ported from Nim's `compiler/injectdestructors.nim`:
//! - [`is_last_read`]: `isLastReadImpl` loop-safe CFG reachability search.
//! - [`is_first_write`]: `nfFirstWrite` definite-uninitialized check.

use crate::ir::{CfgFunction, CfgInstr, DefKind, VarId};

/// Nim `isLastReadImpl` (from `compiler/injectdestructors.nim:115-179`).
///
/// Determines whether the read of `var` at `use_pc` is the *last* possible read
/// of `var` along all reachable control-flow paths, including loop back-edges.
///
/// Returns `true` if no subsequent instruction reachable from `use_pc + 1` can
/// read `var` (or any alias of `var`) before `var` is overwritten (`Def`),
/// killed (`Kill`), or the function exits (`Return` / `EarlyExit`).
#[must_use]
pub fn is_last_read(func: &CfgFunction, var: VarId, use_pc: usize) -> bool {
    let len = func.instrs.len();
    if use_pc + 1 >= len {
        return true;
    }

    let mut marked = vec![false; len];
    let mut stack = vec![use_pc + 1];

    while let Some(mut pc) = stack.pop() {
        while pc < len {
            if marked[pc] {
                break;
            }
            marked[pc] = true;

            match &func.instrs[pc] {
                CfgInstr::Use {
                    var: u,
                    ..
                } => {
                    if func.may_alias(*u, var) {
                        return false;
                    }
                    pc += 1;
                }
                CfgInstr::Def {
                    dst,
                    src,
                    ..
                } => {
                    // RHS is evaluated before LHS is overwritten.
                    if let Some(s) = src
                        && func.may_alias(*s, var)
                    {
                        return false;
                    }
                    // Full overwrite of `var` kills the old value on this path.
                    if *dst == var {
                        break;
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
                } => {
                    stack.push(*target);
                    pc += 1;
                }
                CfgInstr::Loop {
                    target,
                    ..
                } => {
                    // Re-scan from the loop header to verify the next iteration
                    // does not read `var` before redefining it.
                    stack.push(*target);
                    pc += 1;
                }
                CfgInstr::Return {
                    value,
                    ..
                } => {
                    if let Some(v) = value
                        && func.may_alias(*v, var)
                    {
                        return false;
                    }
                    break;
                }
                CfgInstr::EarlyExit {
                    ..
                } => {
                    break;
                }
                CfgInstr::ScopeEnter {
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

    true
}

/// Nim `nfFirstWrite` analysis (from `compiler/injectdestructors.nim:331`).
///
/// Returns `true` if `def_pc` is guaranteed to be the *first* write to `var`
/// along every control-flow path reaching `def_pc` (including across loop
/// back-edges), meaning `var` holds no previously initialized ARC value that
/// requires `Destroy` before assignment.
#[must_use]
pub fn is_first_write(func: &CfgFunction, var: VarId, def_pc: usize) -> bool {
    let Some(CfgInstr::Def {
        dst,
        kind,
        ..
    }) = func.instrs.get(def_pc)
    else {
        return false;
    };
    if *dst != var {
        return false;
    }

    // Variable declarations (`let x = ...` / `var x = ...`) always initialize a fresh slot
    // (their scope destroys them before any enclosing loop can re-enter the declaration).
    if matches!(kind, DefKind::Decl) {
        return true;
    }

    let info = func.var_info(var);
    if info.is_param {
        // Parameters are already initialized on function entry.
        return false;
    }

    // Forward 2-state reachability: (pc, initialized: bool).
    // At most 2 * len states, so guaranteed O(N).
    let len = func.instrs.len();
    let mut visited = vec![[false; 2]; len];
    let mut stack = vec![(0usize, false)];

    while let Some((pc, mut initialized)) = stack.pop() {
        if pc >= len {
            continue;
        }
        let state_idx = usize::from(initialized);
        if visited[pc][state_idx] {
            continue;
        }
        visited[pc][state_idx] = true;

        if pc == def_pc {
            if initialized {
                return false;
            }
            // After executing `def_pc`, `var` becomes initialized; continue exploring
            // so loop back-edges back to `def_pc` are detected as non-first-write.
            initialized = true;
            if pc + 1 < len {
                stack.push((pc + 1, initialized));
            }
            continue;
        }

        match &func.instrs[pc] {
            CfgInstr::Def {
                dst: d,
                ..
            } => {
                if *d == var {
                    initialized = true;
                }
                stack.push((pc + 1, initialized));
            }
            CfgInstr::Kill {
                var: k,
                ..
            } => {
                if *k == var {
                    initialized = false;
                }
                stack.push((pc + 1, initialized));
            }
            CfgInstr::Goto {
                target,
                ..
            } => {
                stack.push((*target, initialized));
            }
            CfgInstr::Fork {
                target,
                ..
            }
            | CfgInstr::Loop {
                target,
                ..
            } => {
                stack.push((*target, initialized));
                stack.push((pc + 1, initialized));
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
                stack.push((pc + 1, initialized));
            }
        }
    }

    true
}

/// Returns `true` if `pc` lies inside any loop's back-edge span `[target..=loop_pc]`.
#[must_use]
pub fn is_in_loop(func: &CfgFunction, pc: usize) -> bool {
    for (idx, instr) in func.instrs.iter().enumerate() {
        if let CfgInstr::Loop {
            target,
            ..
        } = instr
            && *target <= pc
            && pc <= idx
        {
            return true;
        }
    }
    false
}
