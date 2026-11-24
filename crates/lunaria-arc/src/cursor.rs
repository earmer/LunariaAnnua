//! Zero-overhead read-only borrow analysis (`isCursor`, from Nim `injectdestructors.nim:1490`).
//!
//! Identifies immutable local bindings (`let cursor = src`) that only perform
//! non-consuming reads while `src` remains unmodified and alive. Such cursors
//! compile to raw bit-copies (`CursorBorrow` / `FastAsgn`) with zero `RC_INC`
//! and zero `RC_DEC`.

use crate::ir::{CfgFunction, CfgInstr, DefKind, UseKind, VarId};
use crate::liveness::{DfsStep, dfs_from, is_last_read};

/// Determines whether `var` qualifies as a zero-overhead read-only cursor.
#[must_use]
pub fn is_cursor(func: &CfgFunction, var: VarId) -> bool {
    let info = func.var_info(var);
    if !info.is_managed || info.is_mutable || info.is_param {
        return false;
    }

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
                let Some(s) = src.filter(|s| *s != var && func.var_info(*s).is_managed) else {
                    return false;
                };
                def_site = Some((pc, s));
            }
            CfgInstr::Def {
                src: Some(s),
                ..
            } if *s == var => return false,
            CfgInstr::Use {
                var: u,
                kind: UseKind::Consume,
                ..
            } if *u == var => return false,
            CfgInstr::Return {
                value: Some(v),
                ..
            } if *v == var => return false,
            _ => {}
        }
    }

    let Some((def_pc, src)) = def_site else {
        return false;
    };
    !dfs_from(func, def_pc + 1, |pc, instr| {
        let invalidated_var = match instr {
            CfgInstr::Def {
                dst,
                ..
            } => Some(*dst),
            CfgInstr::Kill {
                var: k,
                ..
            } if *k == var => return DfsStep::StopPath,
            CfgInstr::Kill {
                var: k,
                ..
            } => Some(*k),
            CfgInstr::Use {
                var: u,
                kind: UseKind::Consume,
                ..
            } => Some(*u),
            _ => None,
        };
        if invalidated_var.is_some_and(|v| func.may_alias(v, src) && !is_last_read(func, var, pc)) {
            DfsStep::Found
        } else {
            DfsStep::Continue
        }
    })
}

/// Computes all cursor variables in `func`.
#[must_use]
pub fn find_cursors(func: &CfgFunction) -> Vec<VarId> {
    func.vars.iter().map(|v| v.id).filter(|&id| is_cursor(func, id)).collect()
}
