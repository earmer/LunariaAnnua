//! Pass 3: Redundant Bounds-Check Hoisting & Elimination (BCE).

use std::collections::HashSet;

use lunaria_syntax::BinOp;

use super::cfg::{DomTree, NaturalLoop, find_natural_loops};
use crate::ir::{BlockId, CmpOp, DEF_PARAM, InstOp, IrFunc, IrType, Terminator, ValId};

/// Eliminates:
/// 1. Dominated duplicate `BoundsCheck(idx, len)` (same SSA `ValId`s).
/// 2. Bitmask-bounded `BoundsCheck(x & K, len)` inside a loop -> hoists single
///    `BoundsCheck(K, len)` to the preheader when the loop executes at least once.
pub fn pass_bce(func: &mut IrFunc) {
    let dom = DomTree::compute(func);
    let loops = find_natural_loops(func, &dom);

    // 3a. Bitmask range check hoisting (e.g. `slot = (state >> 16) & 1023` in 07_order_pipeline).
    // P0-5: Only hoist when `len` dominates `preheader` AND the loop is proven to execute >= 1 iteration.
    let val_def_block = compute_val_def_blocks(func);
    for lp in &loops {
        let Some(preheader) = lp.preheader else {
            continue;
        };
        if !loop_executes_at_least_once(func, lp, preheader) {
            continue;
        }
        let mut hoisted_masks: HashSet<(i64, ValId)> = HashSet::new();
        for &bb in &lp.body {
            let insts = func.blocks[bb.0 as usize].insts.clone();
            for iid in insts {
                let InstOp::BoundsCheck {
                    idx,
                    len,
                } = func.insts[iid.0 as usize].op
                else {
                    continue;
                };
                let len_dominates_pre = val_def_block[len.0 as usize]
                    .is_none_or(|def_bb| dom.dominates(def_bb, preheader));
                if !len_dominates_pre {
                    continue;
                }
                if let Some(mask) = constant_bitmask_upper_bound(func, idx) {
                    if hoisted_masks.insert((mask, len)) {
                        let (_, Some(k_val)) =
                            func.push_inst(preheader, Some(IrType::I64), InstOp::ConstI64(mask))
                        else {
                            continue;
                        };
                        func.push_inst(
                            preheader,
                            None,
                            InstOp::BoundsCheck {
                                idx: k_val,
                                len,
                            },
                        );
                    }
                    func.insts[iid.0 as usize].op = InstOp::Nop;
                }
            }
        }
    }

    // 3b. Dominated duplicate BoundsCheck(idx, len) elimination.
    let mut checks_by_block: Vec<Vec<(ValId, ValId)>> = vec![Vec::new(); func.blocks.len()];
    for &bb in &dom.rpo {
        let b = bb.0 as usize;
        let mut known: HashSet<(ValId, ValId)> = HashSet::new();
        let mut cur = dom.idom[b];
        if cur != b && cur != usize::MAX {
            loop {
                for &pair in &checks_by_block[cur] {
                    known.insert(pair);
                }
                let next = dom.idom[cur];
                if next == cur || next == usize::MAX {
                    break;
                }
                cur = next;
            }
        }
        for &iid in &func.blocks[b].insts {
            if let InstOp::BoundsCheck {
                idx,
                len,
            } = func.insts[iid.0 as usize].op
            {
                if !known.insert((idx, len)) {
                    func.insts[iid.0 as usize].op = InstOp::Nop;
                } else {
                    checks_by_block[b].push((idx, len));
                }
            }
        }
    }
}

fn constant_bitmask_upper_bound(func: &IrFunc, idx: ValId) -> Option<i64> {
    let def = func.val_defs[idx.0 as usize];
    if def == DEF_PARAM {
        return None;
    }
    if let InstOp::BinOp {
        op: BinOp::BitAnd,
        rhs,
        ..
    } = func.insts[def.0 as usize].op
    {
        let rdef = func.val_defs[rhs.0 as usize];
        if rdef != DEF_PARAM
            && let InstOp::ConstI64(k) = func.insts[rdef.0 as usize].op
            && k >= 0
        {
            return Some(k);
        }
    }
    None
}

fn compute_val_def_blocks(func: &IrFunc) -> Vec<Option<BlockId>> {
    let mut def_block = vec![None; func.val_types.len()];
    for (b, block) in func.blocks.iter().enumerate() {
        let bb = BlockId(b as u32);
        for &p in &block.params {
            def_block[p.0 as usize] = Some(bb);
        }
        for &iid in &block.insts {
            if let Some(res) = func.insts[iid.0 as usize].result {
                def_block[res.0 as usize] = Some(bb);
            }
            if let InstOp::ArrHdr {
                len_val,
                ..
            } = func.insts[iid.0 as usize].op
            {
                def_block[len_val.0 as usize] = Some(bb);
            }
        }
    }
    def_block
}

/// Returns true if `lp` is guaranteed to execute at least 1 iteration (either a post-tested loop
/// where the header itself is the body, or a pre-tested `init < limit` loop with constant `init < limit`).
fn loop_executes_at_least_once(func: &IrFunc, lp: &NaturalLoop, preheader: BlockId) -> bool {
    let hdr = &func.blocks[lp.header.0 as usize];
    if lp.body.len() == 1 {
        return true;
    }
    if let Terminator::Branch {
        cond,
        ..
    } = hdr.term
        && let def = func.val_defs[cond.0 as usize]
        && def != DEF_PARAM
        && let InstOp::Cmp {
            op,
            lhs,
            rhs,
        } = func.insts[def.0 as usize].op
        && let Some(param_idx) = hdr.params.iter().position(|&p| p == lhs)
        && let Terminator::Jump {
            ref args,
            ..
        } = func.blocks[preheader.0 as usize].term
        && let Some(&init_val) = args.get(param_idx)
        && let (Some(init_k), Some(limit_k)) =
            (const_i64_of(func, init_val), const_i64_of(func, rhs))
    {
        return match op {
            CmpOp::LtI64 => init_k < limit_k,
            CmpOp::LeI64 => init_k <= limit_k,
            _ => false,
        };
    }
    false
}

fn const_i64_of(func: &IrFunc, v: ValId) -> Option<i64> {
    let def = func.val_defs[v.0 as usize];
    if def == DEF_PARAM {
        return None;
    }
    match func.insts[def.0 as usize].op {
        InstOp::ConstI64(k) => Some(k),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::FnId;
    use crate::ir::opt::optimize_flat_with_flags;

    #[test]
    fn bce_eliminates_dominated_duplicate_bounds_check() {
        let mut f = IrFunc::new(FnId(0), "dup_bce".into(), IrType::I64);
        let idx = f.new_val(IrType::I64, DEF_PARAM);
        let len = f.new_val(IrType::I64, DEF_PARAM);
        f.params.push((idx, IrType::I64, false));
        f.params.push((len, IrType::I64, false));

        let entry = f.new_block();
        let next = f.new_block();
        f.push_inst(
            entry,
            None,
            InstOp::BoundsCheck {
                idx,
                len,
            },
        );
        f.set_term(
            entry,
            Terminator::Jump {
                target: next,
                args: vec![],
            },
        );
        f.push_inst(
            next,
            None,
            InstOp::BoundsCheck {
                idx,
                len,
            },
        );
        f.set_term(
            next,
            Terminator::Return {
                vals: vec![idx],
            },
        );
        f.recompute_preds();

        pass_bce(&mut f);
        let live_checks =
            f.insts.iter().filter(|i| matches!(i.op, InstOp::BoundsCheck { .. })).count();
        assert_eq!(live_checks, 1, "dominated duplicate BoundsCheck should be eliminated");
    }

    #[test]
    fn licm_and_bce_hoist_array_header_and_bitmask_check() {
        let mut f = IrFunc::new(FnId(0), "licm_bce_test".into(), IrType::I64);
        let arr = f.new_val(IrType::ArcHandle, DEF_PARAM);
        f.params.push((arr, IrType::ArcHandle, false));

        let pre = f.new_block();
        let hdr = f.new_block();
        let exit = f.new_block();

        let zero = f.push_inst(pre, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap();
        let mask = f.push_inst(pre, Some(IrType::I64), InstOp::ConstI64(1023)).1.unwrap();
        f.set_term(
            pre,
            Terminator::Jump {
                target: hdr,
                args: vec![zero],
            },
        );

        let iv = f.add_block_param(hdr, IrType::I64);
        let idx = f
            .push_inst(
                hdr,
                Some(IrType::I64),
                InstOp::BinOp {
                    op: BinOp::BitAnd,
                    lhs: iv,
                    rhs: mask,
                    is_float: false,
                    is_unsigned: false,
                },
            )
            .1
            .unwrap();
        let v = f
            .push_inst(
                hdr,
                Some(IrType::I64),
                InstOp::ArrGet1 {
                    arr,
                    idx,
                },
            )
            .1
            .unwrap();
        f.push_inst(
            hdr,
            None,
            InstOp::ArrSet1 {
                arr,
                idx,
                val: v,
            },
        );
        let next = f
            .push_inst(
                hdr,
                Some(IrType::I64),
                InstOp::AddI64Imm {
                    lhs: iv,
                    imm: 1,
                },
            )
            .1
            .unwrap();
        let cond = f
            .push_inst(
                hdr,
                Some(IrType::Bool),
                InstOp::Cmp {
                    op: CmpOp::LtI64,
                    lhs: next,
                    rhs: mask,
                },
            )
            .1
            .unwrap();
        f.set_term(
            hdr,
            Terminator::Branch {
                cond,
                then_bb: hdr,
                then_args: vec![next],
                else_bb: exit,
                else_args: vec![],
            },
        );
        f.set_term(
            exit,
            Terminator::Return {
                vals: vec![v],
            },
        );

        optimize_flat_with_flags(&mut f, true);

        let pre_insts = &f.blocks[pre.0 as usize].insts;
        let hdr_pos = pre_insts
            .iter()
            .position(|&id| matches!(f.insts[id.0 as usize].op, InstOp::ArrHdr { .. }))
            .expect("ArrHdr in preheader");
        let bce_pos = pre_insts
            .iter()
            .position(|&id| matches!(f.insts[id.0 as usize].op, InstOp::BoundsCheck { .. }))
            .expect("BoundsCheck in preheader");
        assert!(hdr_pos < bce_pos, "ArrHdr ({hdr_pos}) must precede BoundsCheck ({bce_pos})");
        assert!(!f.blocks[hdr.0 as usize].insts.iter().any(|&id| matches!(
            f.insts[id.0 as usize].op,
            InstOp::BoundsCheck { .. } | InstOp::Retain(_) | InstOp::Release(_)
        )));
        assert!(
            f.blocks[hdr.0 as usize]
                .insts
                .iter()
                .any(|&id| matches!(f.insts[id.0 as usize].op, InstOp::ArrGet1Raw { .. }))
        );
    }

    #[test]
    fn p0_5_bce_does_not_hoist_bitmask_check_out_of_possibly_empty_loop() {
        let mut f = IrFunc::new(FnId(0), "empty_loop_bce".into(), IrType::I64);
        let arr = f.new_val(IrType::ArcHandle, DEF_PARAM);
        let n = f.new_val(IrType::I64, DEF_PARAM); // unknown n (could be 0!)
        f.params.push((arr, IrType::ArcHandle, false));
        f.params.push((n, IrType::I64, false));

        let pre = f.new_block();
        let hdr = f.new_block();
        let body = f.new_block();
        let exit = f.new_block();

        let zero = f.push_inst(pre, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap();
        let mask = f.push_inst(pre, Some(IrType::I64), InstOp::ConstI64(1023)).1.unwrap();
        f.set_term(
            pre,
            Terminator::Jump {
                target: hdr,
                args: vec![zero],
            },
        );

        let iv = f.add_block_param(hdr, IrType::I64);
        let cond = f
            .push_inst(
                hdr,
                Some(IrType::Bool),
                InstOp::Cmp {
                    op: CmpOp::LtI64,
                    lhs: iv,
                    rhs: n,
                },
            )
            .1
            .unwrap();
        f.set_term(
            hdr,
            Terminator::Branch {
                cond,
                then_bb: body,
                then_args: vec![],
                else_bb: exit,
                else_args: vec![],
            },
        );
        let idx = f
            .push_inst(
                body,
                Some(IrType::I64),
                InstOp::BinOp {
                    op: BinOp::BitAnd,
                    lhs: iv,
                    rhs: mask,
                    is_float: false,
                    is_unsigned: false,
                },
            )
            .1
            .unwrap();
        let _v = f
            .push_inst(
                body,
                Some(IrType::I64),
                InstOp::ArrGet1 {
                    arr,
                    idx,
                },
            )
            .1
            .unwrap();
        let next = f
            .push_inst(
                body,
                Some(IrType::I64),
                InstOp::AddI64Imm {
                    lhs: iv,
                    imm: 1,
                },
            )
            .1
            .unwrap();
        f.set_term(
            body,
            Terminator::Jump {
                target: hdr,
                args: vec![next],
            },
        );
        f.set_term(
            exit,
            Terminator::Return {
                vals: vec![zero],
            },
        );

        optimize_flat_with_flags(&mut f, true);
        assert!(
            !f.blocks[pre.0 as usize]
                .insts
                .iter()
                .any(|&id| matches!(f.insts[id.0 as usize].op, InstOp::BoundsCheck { .. }))
        );
    }
}
