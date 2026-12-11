//! Shared CFG/SSA analysis and rewrite primitives for [`SemFunc`] passes:
//! Cooper-Harvey-Kennedy dominator tree, copy-chain resolution, and value substitution.

use crate::ir::sem::{SemFunc, SemOp, SemTerminator};
use crate::ir::{BlockId, DEF_PARAM, ValId};

/// Dominator tree over [`SemFunc`] computed via the Cooper-Harvey-Kennedy iterative algorithm.
pub struct SemDomTree {
    pub rpo: Vec<BlockId>,
    pub idom: Vec<usize>, // indexed by BlockId.0; sentinel = usize::MAX
}

impl SemDomTree {
    /// Computes the dominator tree for `func` rooted at `BlockId(0)`.
    pub fn compute(func: &SemFunc) -> Self {
        let n = func.blocks.len();
        let rpo = func.rpo();
        let mut rpo_idx = vec![usize::MAX; n];
        for (i, &bb) in rpo.iter().enumerate() {
            rpo_idx[bb.0 as usize] = i;
        }
        let mut idom = vec![usize::MAX; n];
        if !rpo.is_empty() {
            idom[rpo[0].0 as usize] = rpo[0].0 as usize;
        }

        let intersect =
            |mut b1: usize, mut b2: usize, idom: &[usize], rpo_idx: &[usize]| -> usize {
                while b1 != b2 {
                    while rpo_idx[b1] > rpo_idx[b2] {
                        b1 = idom[b1];
                    }
                    while rpo_idx[b2] > rpo_idx[b1] {
                        b2 = idom[b2];
                    }
                }
                b1
            };

        let mut changed = true;
        while changed {
            changed = false;
            for &bb in rpo.iter().skip(1) {
                let b = bb.0 as usize;
                let mut new_idom = usize::MAX;
                for &p in &func.blocks[b].preds {
                    let pi = p.0 as usize;
                    if idom[pi] != usize::MAX {
                        new_idom = if new_idom == usize::MAX {
                            pi
                        } else {
                            intersect(pi, new_idom, &idom, &rpo_idx)
                        };
                    }
                }
                if new_idom != usize::MAX && idom[b] != new_idom {
                    idom[b] = new_idom;
                    changed = true;
                }
            }
        }

        Self {
            rpo,
            idom,
        }
    }

    /// Returns `true` if block `a` dominates block `b`.
    pub fn dominates(&self, a: BlockId, b: BlockId) -> bool {
        let target = a.0 as usize;
        let mut cur = b.0 as usize;
        if self.idom[cur] == usize::MAX {
            return false;
        }
        loop {
            if cur == target {
                return true;
            }
            let next = self.idom[cur];
            if next == cur || next == usize::MAX {
                return false;
            }
            cur = next;
        }
    }
}

/// Follows `SemOp::Copy` chains to the underlying `ValId`, with a cycle guard.
pub fn resolve_val(func: &SemFunc, mut v: ValId) -> ValId {
    for _ in 0..func.val_defs.len() {
        let Some(&def) = func.val_defs.get(v.0 as usize) else {
            break;
        };
        if def == DEF_PARAM {
            break;
        }
        let Some(inst) = func.insts.get(def.0 as usize) else {
            break;
        };
        let SemOp::Copy(src) = inst.op else {
            break;
        };
        if src == v {
            break;
        }
        v = src;
    }
    v
}

/// Rewrites every use of `from` to `to` across all instructions and block terminators in `func`.
pub fn rewrite_all_uses(func: &mut SemFunc, from: ValId, to: ValId) {
    if from == to {
        return;
    }
    for inst in &mut func.insts {
        inst.op.for_each_use_mut(|v| {
            if *v == from {
                *v = to;
            }
        });
    }
    for b in &mut func.blocks {
        b.term.for_each_use_mut(|v| {
            if *v == from {
                *v = to;
            }
        });
    }
}

/// Removes blocks unreachable from `BlockId(0)`, remaps `BlockId`s in RPO order,
/// and recomputes predecessor lists.
pub fn prune_unreachable_blocks(func: &mut SemFunc) {
    let rpo = func.rpo();
    if rpo.len() < func.blocks.len() && !rpo.is_empty() {
        let mut remap = vec![None; func.blocks.len()];
        for (new_idx, &old_bb) in rpo.iter().enumerate() {
            remap[old_bb.0 as usize] = Some(BlockId(new_idx as u32));
        }
        let mut old_blocks: Vec<Option<_>> = func.blocks.drain(..).map(Some).collect();
        for &old_bb in &rpo {
            let mut blk = old_blocks[old_bb.0 as usize].take().expect("rpo block");
            match &mut blk.term {
                SemTerminator::Jump {
                    target,
                    ..
                } => {
                    *target = remap[target.0 as usize].expect("reachable target");
                }
                SemTerminator::Branch {
                    then_bb,
                    else_bb,
                    ..
                } => {
                    *then_bb = remap[then_bb.0 as usize].expect("reachable then_bb");
                    *else_bb = remap[else_bb.0 as usize].expect("reachable else_bb");
                }
                SemTerminator::Return {
                    ..
                }
                | SemTerminator::Unreachable => {}
            }
            func.blocks.push(blk);
        }
    }
    func.recompute_preds();
}
