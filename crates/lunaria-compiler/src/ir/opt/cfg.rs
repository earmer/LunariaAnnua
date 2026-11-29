//! Shared CFG/SSA analysis and rewrite primitives for `ir::opt` passes:
//! dominator tree, natural loop detection, and SSA value substitution.

use std::collections::{HashMap, HashSet};

use crate::ir::{BlockId, IrFunc, Terminator, ValId};

/// Dominator tree computed via the Cooper-Harvey-Kennedy iterative algorithm.
pub(super) struct DomTree {
    pub(super) rpo: Vec<BlockId>,
    pub(super) idom: Vec<usize>, // indexed by BlockId.0; sentinel = usize::MAX
}

impl DomTree {
    pub(super) fn compute(func: &IrFunc) -> Self {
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

    pub(super) fn dominates(&self, a: BlockId, b: BlockId) -> bool {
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

/// Natural loop detected by a back-edge `latch -> header` where `dom(header, latch)`.
pub(super) struct NaturalLoop {
    pub(super) header: BlockId,
    pub(super) preheader: Option<BlockId>,
    pub(super) body: HashSet<BlockId>,
}

pub(super) fn find_natural_loops(func: &IrFunc, dom: &DomTree) -> Vec<NaturalLoop> {
    let mut loops: HashMap<BlockId, HashSet<BlockId>> = HashMap::new();
    for &bb in &dom.rpo {
        let mut check_edge = |target: BlockId| {
            if dom.dominates(target, bb) {
                let body = loops.entry(target).or_default();
                body.insert(target);
                let mut stack = vec![bb];
                while let Some(cur) = stack.pop() {
                    if body.insert(cur) {
                        for &p in &func.blocks[cur.0 as usize].preds {
                            stack.push(p);
                        }
                    }
                }
            }
        };
        match &func.blocks[bb.0 as usize].term {
            Terminator::Jump {
                target,
                ..
            } => check_edge(*target),
            Terminator::Branch {
                then_bb,
                else_bb,
                ..
            }
            | Terminator::BranchCmp {
                then_bb,
                else_bb,
                ..
            } => {
                check_edge(*then_bb);
                check_edge(*else_bb);
            }
            Terminator::Return {
                ..
            }
            | Terminator::Unreachable => {}
        }
    }

    loops
        .into_iter()
        .map(|(header, body)| {
            let outside_preds: Vec<BlockId> = func.blocks[header.0 as usize]
                .preds
                .iter()
                .copied()
                .filter(|p| !body.contains(p))
                .collect();
            let preheader = if outside_preds.len() == 1 {
                Some(outside_preds[0])
            } else {
                None
            };
            NaturalLoop {
                header,
                preheader,
                body,
            }
        })
        .collect()
}

pub(super) fn resolve_val(mut v: ValId, map: &HashMap<ValId, ValId>) -> ValId {
    while let Some(&next) = map.get(&v) {
        if next == v {
            break;
        }
        v = next;
    }
    v
}

pub(super) fn rewrite_all_uses(func: &mut IrFunc, map: &HashMap<ValId, ValId>) {
    let r = |v: &mut ValId| *v = resolve_val(*v, map);
    for inst in &mut func.insts {
        inst.op.for_each_use_mut(r);
    }
    for b in &mut func.blocks {
        b.term.for_each_use_mut(r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::FnId;
    use crate::ir::{DEF_PARAM, InstOp, IrType};

    #[test]
    fn dom_tree_and_natural_loops_detect_single_preheader_loop() {
        let mut f = IrFunc::new(FnId(0), "cfg_loop".into(), IrType::I64);
        let cond = f.new_val(IrType::Bool, DEF_PARAM);
        f.params.push((cond, IrType::Bool, false));
        let pre = f.new_block();
        let hdr = f.new_block();
        let exit = f.new_block();
        let zero = f.push_inst(pre, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap();
        f.set_term(
            pre,
            Terminator::Jump {
                target: hdr,
                args: vec![],
            },
        );
        f.set_term(
            hdr,
            Terminator::Branch {
                cond,
                then_bb: hdr,
                then_args: vec![],
                else_bb: exit,
                else_args: vec![],
            },
        );
        f.set_term(
            exit,
            Terminator::Return {
                vals: vec![zero],
            },
        );
        f.recompute_preds();

        let dom = DomTree::compute(&f);
        assert!(dom.dominates(pre, hdr));
        assert!(dom.dominates(hdr, exit));
        assert!(!dom.dominates(exit, hdr));

        let loops = find_natural_loops(&f, &dom);
        assert_eq!(loops.len(), 1);
        assert_eq!(loops[0].header, hdr);
        assert_eq!(loops[0].preheader, Some(pre));
        assert!(loops[0].body.contains(&hdr));
        assert!(!loops[0].body.contains(&pre));
    }
}
