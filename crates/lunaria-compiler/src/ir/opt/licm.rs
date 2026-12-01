//! Pass 2: Loop-Invariant Constant & Array Header LICM.

use std::collections::{HashMap, HashSet};

use super::cfg::{DomTree, NaturalLoop, find_natural_loops, rewrite_all_uses};
use crate::ir::{BlockId, DEF_PARAM, Inst, InstId, InstOp, IrFunc, IrType, ValId};

/// Hoists loop-invariant constants and `(data_ptr, len) = ArrHdr(arr)` to loop preheaders
/// when `arr` is loop-invariant and no `ArrayPush` or `Call` occurs in the loop.
pub fn pass_array_licm(func: &mut IrFunc) {
    let dom = DomTree::compute(func);
    let loops = find_natural_loops(func, &dom);

    for lp in loops {
        let Some(preheader) = lp.preheader else {
            continue;
        };
        hoist_loop_consts(func, &lp, preheader);
        hoist_loop_array_headers(func, &lp, preheader);
    }
}

fn hoist_loop_consts(func: &mut IrFunc, lp: &NaturalLoop, preheader: BlockId) {
    let mut const_map: HashMap<i64, ValId> = HashMap::new();
    let mut const_repl: HashMap<ValId, ValId> = HashMap::new();
    for &bb in &lp.body {
        let old_insts = std::mem::take(&mut func.blocks[bb.0 as usize].insts);
        let mut kept = Vec::with_capacity(old_insts.len());
        for iid in old_insts {
            if let InstOp::ConstI64(v) = func.insts[iid.0 as usize].op
                && let Some(res) = func.insts[iid.0 as usize].result
            {
                if let Some(&existing) = const_map.get(&v) {
                    const_repl.insert(res, existing);
                    func.insts[iid.0 as usize].op = InstOp::Nop;
                } else {
                    const_map.insert(v, res);
                    func.blocks[preheader.0 as usize].insts.push(iid);
                }
            } else {
                kept.push(iid);
            }
        }
        func.blocks[bb.0 as usize].insts = kept;
    }
    if !const_repl.is_empty() {
        rewrite_all_uses(func, &const_repl);
    }
}

fn hoist_loop_array_headers(func: &mut IrFunc, lp: &NaturalLoop, preheader: BlockId) {
    // Conservative alias safety (P0-1): if ANY ArrayPush or Call occurs in the loop body,
    // an aliased array handle could reallocate its buffer, so do not hoist ArrHdr for this loop.
    let mut has_reallocating_op = false;
    let mut candidate_arrays: Vec<ValId> = Vec::new();
    let mut seen_cand: HashSet<ValId> = HashSet::new();

    for &bb in &lp.body {
        let insts = func.blocks[bb.0 as usize].insts.clone();
        for iid in insts {
            match &func.insts[iid.0 as usize].op {
                InstOp::ArrayPush {
                    ..
                }
                | InstOp::Call {
                    ..
                } => {
                    has_reallocating_op = true;
                }
                InstOp::ArrGet1 {
                    arr,
                    ..
                }
                | InstOp::ArrSet1 {
                    arr,
                    ..
                }
                | InstOp::ElemAddr {
                    arr,
                    ..
                } if seen_cand.insert(*arr) => {
                    candidate_arrays.push(*arr);
                }
                _ => {}
            }
        }
    }
    if has_reallocating_op {
        return;
    }

    // Filter to loop-invariant arrays.
    let mut hoisted: HashMap<ValId, (ValId /* data_ptr */, ValId /* len */)> = HashMap::new();
    for arr in candidate_arrays {
        let def = func.val_defs[arr.0 as usize];
        let invariant = if def == DEF_PARAM {
            !lp.body.iter().any(|&b| func.blocks[b.0 as usize].params.contains(&arr))
        } else {
            !lp.body.iter().any(|&b| func.blocks[b.0 as usize].insts.contains(&def))
        };
        if !invariant {
            continue;
        }

        let len_val = func.new_val(IrType::I64, DEF_PARAM);
        let (hdr_iid, Some(data_ptr)) = func.push_inst(
            preheader,
            Some(IrType::Ptr),
            InstOp::ArrHdr {
                arr,
                len_val,
            },
        ) else {
            continue;
        };
        func.val_defs[len_val.0 as usize] = hdr_iid;
        hoisted.insert(arr, (data_ptr, len_val));
    }

    if hoisted.is_empty() {
        return;
    }

    // Rewrite ArrGet1 / ArrSet1 / ElemAddr in the loop body to BoundsCheck + Raw op.
    for &bb in &lp.body {
        let old_insts = std::mem::take(&mut func.blocks[bb.0 as usize].insts);
        let mut new_insts = Vec::with_capacity(old_insts.len() + 4);
        for iid in old_insts {
            let op = func.insts[iid.0 as usize].op.clone();
            match op {
                InstOp::ArrGet1 {
                    arr,
                    idx,
                } if hoisted.contains_key(&arr) => {
                    let (data_ptr, len) = hoisted[&arr];
                    push_bounds_check(func, &mut new_insts, idx, len);
                    func.insts[iid.0 as usize].op = InstOp::ArrGet1Raw {
                        data_ptr,
                        idx,
                    };
                    new_insts.push(iid);
                }
                InstOp::ArrSet1 {
                    arr,
                    idx,
                    val,
                } if hoisted.contains_key(&arr) => {
                    let (data_ptr, len) = hoisted[&arr];
                    push_bounds_check(func, &mut new_insts, idx, len);
                    func.insts[iid.0 as usize].op = InstOp::ArrSet1Raw {
                        data_ptr,
                        idx,
                        val,
                    };
                    new_insts.push(iid);
                }
                InstOp::ElemAddr {
                    arr,
                    idx,
                    stride_slots,
                } if hoisted.contains_key(&arr) => {
                    let (data_ptr, len) = hoisted[&arr];
                    push_bounds_check(func, &mut new_insts, idx, len);
                    func.insts[iid.0 as usize].op = InstOp::ElemAddrRaw {
                        data_ptr,
                        idx,
                        stride_slots,
                    };
                    new_insts.push(iid);
                }
                _ => new_insts.push(iid),
            }
        }
        func.blocks[bb.0 as usize].insts = new_insts;
    }
}

fn push_bounds_check(func: &mut IrFunc, out: &mut Vec<InstId>, idx: ValId, len: ValId) {
    let bc = InstId(func.insts.len() as u32);
    func.insts.push(Inst {
        result: None,
        op: InstOp::BoundsCheck {
            idx,
            len,
        },
    });
    out.push(bc);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::FnId;
    use crate::ir::{CmpOp, Terminator};

    #[test]
    fn licm_hoists_array_header_and_rewrites_to_raw_access() {
        let mut f = IrFunc::new(FnId(0), "licm_only".into(), IrType::I64);
        let arr = f.new_val(IrType::ArcHandle, DEF_PARAM);
        f.params.push((arr, IrType::ArcHandle, false));

        let pre = f.new_block();
        let hdr = f.new_block();
        let exit = f.new_block();
        let zero = f.push_inst(pre, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap();
        let ten = f.push_inst(pre, Some(IrType::I64), InstOp::ConstI64(10)).1.unwrap();
        f.set_term(
            pre,
            Terminator::Jump {
                target: hdr,
                args: vec![zero],
            },
        );
        let iv = f.add_block_param(hdr, IrType::I64);
        let v = f
            .push_inst(
                hdr,
                Some(IrType::I64),
                InstOp::ArrGet1 {
                    arr,
                    idx: iv,
                },
            )
            .1
            .unwrap();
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
                    rhs: ten,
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
        f.recompute_preds();

        pass_array_licm(&mut f);
        assert!(
            f.blocks[pre.0 as usize]
                .insts
                .iter()
                .any(|&id| matches!(f.insts[id.0 as usize].op, InstOp::ArrHdr { .. }))
        );
        assert!(
            f.blocks[hdr.0 as usize]
                .insts
                .iter()
                .any(|&id| matches!(f.insts[id.0 as usize].op, InstOp::ArrGet1Raw { .. }))
        );
    }

    #[test]
    fn p0_1_licm_refuses_hoist_when_aliased_push_in_loop() {
        let mut f = IrFunc::new(FnId(0), "alias_push".into(), IrType::I64);
        let a = f.new_val(IrType::ArcHandle, DEF_PARAM);
        let b = f.new_val(IrType::ArcHandle, DEF_PARAM);
        f.params.push((a, IrType::ArcHandle, false));
        f.params.push((b, IrType::ArcHandle, false));

        let pre = f.new_block();
        let hdr = f.new_block();
        let exit = f.new_block();
        let zero = f.push_inst(pre, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap();
        let ten = f.push_inst(pre, Some(IrType::I64), InstOp::ConstI64(10)).1.unwrap();
        f.set_term(
            pre,
            Terminator::Jump {
                target: hdr,
                args: vec![zero],
            },
        );

        let iv = f.add_block_param(hdr, IrType::I64);
        f.push_inst(
            hdr,
            None,
            InstOp::ArrayPush {
                arr: b,
                vals: vec![iv],
            },
        );
        let v = f
            .push_inst(
                hdr,
                Some(IrType::I64),
                InstOp::ArrGet1 {
                    arr: a,
                    idx: iv,
                },
            )
            .1
            .unwrap();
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
                    rhs: ten,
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
        f.recompute_preds();

        pass_array_licm(&mut f);
        assert!(
            !f.blocks[pre.0 as usize]
                .insts
                .iter()
                .any(|&id| matches!(f.insts[id.0 as usize].op, InstOp::ArrHdr { .. })),
            "P0-1: ArrHdr must NOT be hoisted when any ArrayPush occurs in the loop"
        );
    }
}
