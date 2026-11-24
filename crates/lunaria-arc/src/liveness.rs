//! Dataflow liveness analyses ported from Nim's `compiler/injectdestructors.nim`:
//! - [`is_last_read`]: `isLastReadImpl` loop-safe CFG reachability search.
//! - [`is_first_write`]: `nfFirstWrite` definite-uninitialized check.

use crate::ir::{CfgFunction, CfgInstr, DefKind, Span, VarId};

pub(crate) enum DfsStep {
    Continue,
    StopPath,
    Found,
}

/// 1-state forward CFG DFS from `start_pc`. Returns `true` if `visit` returns `DfsStep::Found`.
pub(crate) fn dfs_from(
    func: &CfgFunction,
    start_pc: usize,
    mut visit: impl FnMut(usize, &CfgInstr) -> DfsStep,
) -> bool {
    let len = func.instrs.len();
    if start_pc >= len {
        return false;
    }

    let mut marked = vec![false; len];
    let mut stack = vec![start_pc];

    while let Some(mut pc) = stack.pop() {
        while pc < len {
            if marked[pc] {
                break;
            }
            marked[pc] = true;

            let instr = &func.instrs[pc];
            match visit(pc, instr) {
                DfsStep::Found => return true,
                DfsStep::StopPath => break,
                DfsStep::Continue => {}
            }

            let (next, branch) = instr.next_pcs(pc);
            if let Some(b) = branch {
                stack.push(b);
            }
            match next {
                Some(n) => pc = n,
                None => break,
            }
        }
    }

    false
}

/// Nim `isLastReadImpl` (from `compiler/injectdestructors.nim:115-179`).
///
/// Determines whether the read of `var` at `use_pc` is the *last* possible read
/// of `var` along all reachable control-flow paths, including loop back-edges.
#[must_use]
pub fn is_last_read(func: &CfgFunction, var: VarId, use_pc: usize) -> bool {
    !dfs_from(func, use_pc + 1, |_, instr| match instr {
        CfgInstr::Use {
            var: u,
            ..
        } if func.may_alias(*u, var) => DfsStep::Found,
        CfgInstr::Def {
            src: Some(s),
            ..
        } if func.may_alias(*s, var) => DfsStep::Found,
        CfgInstr::Def {
            dst,
            ..
        } if *dst == var => DfsStep::StopPath,
        CfgInstr::Kill {
            var: k,
            ..
        } if *k == var => DfsStep::StopPath,
        CfgInstr::Return {
            value: Some(v),
            ..
        } if func.may_alias(*v, var) => DfsStep::Found,
        _ => DfsStep::Continue,
    })
}

/// Nim `nfFirstWrite` analysis (from `compiler/injectdestructors.nim:331`).
///
/// Returns `true` if `def_pc` is guaranteed to be the *first* write to `var`
/// along every control-flow path reaching `def_pc` (including across loop
/// back-edges), meaning `var` holds no previously initialized ARC value that
/// requires `Destroy` before assignment.
#[must_use]
pub fn is_first_write(func: &CfgFunction, var: VarId, def_pc: usize) -> bool {
    match func.instrs.get(def_pc) {
        Some(CfgInstr::Def {
            dst,
            kind,
            ..
        }) if *dst == var => {
            matches!(kind, DefKind::Decl)
                || (!func.var_info(var).is_param
                    && !reach_two_state(func, var, 0, false, def_pc, &[], false))
        }
        _ => false,
    }
}

/// Forward 2-state reachability `(pc, state: bool)` from `(start_pc, init_state)`.
/// Returns `true` if `target_pc` is reached with `state == true`.
pub(crate) fn reach_two_state(
    func: &CfgFunction,
    var: VarId,
    start_pc: usize,
    init_state: bool,
    target_pc: usize,
    moved_pcs: &[(usize, Span)],
    stop_at_target: bool,
) -> bool {
    let len = func.instrs.len();
    if start_pc >= len || target_pc >= len {
        return false;
    }

    let mut visited = vec![[false; 2]; len];
    let mut stack = vec![(start_pc, init_state)];

    while let Some((pc, mut state)) = stack.pop() {
        if pc >= len || visited[pc][usize::from(state)] {
            continue;
        }
        visited[pc][usize::from(state)] = true;

        if pc == target_pc {
            if state {
                return true;
            }
            if stop_at_target {
                continue;
            }
        }

        if moved_pcs.iter().any(|&(p, _)| p == pc) {
            state = false;
        }

        let instr = &func.instrs[pc];
        match instr {
            CfgInstr::Def {
                dst,
                ..
            } if *dst == var => state = true,
            CfgInstr::Kill {
                var: k,
                ..
            } if *k == var => state = false,
            _ => {}
        }

        let (next, branch) = instr.next_pcs(pc);
        if let Some(n) = next {
            stack.push((n, state));
        }
        if let Some(b) = branch {
            stack.push((b, state));
        }
    }

    false
}

/// Returns `true` if `pc` lies inside any loop's back-edge span `[target..=loop_pc]`.
#[must_use]
pub fn is_in_loop(func: &CfgFunction, pc: usize) -> bool {
    func.instrs.iter().enumerate().any(
        |(idx, instr)| matches!(instr, CfgInstr::Loop { target, .. } if *target <= pc && pc <= idx),
    )
}
