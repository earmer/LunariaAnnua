//! Pass 4: Compile-Time ARC Elision (Borrow-by-Default).

use std::collections::{HashMap, HashSet};

use super::cfg::DomTree;
use crate::ir::{BlockId, Inst, InstId, InstOp, IrFunc, IrType, Terminator, ValId, regalloc};

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
enum ArcValue {
    Arc(ValId),
    Str([ValId; 2]),
}

impl ArcValue {
    fn release(self) -> InstOp {
        match self {
            Self::Arc(v) => InstOp::Release(v),
            Self::Str(s) => InstOp::StrRelease(s),
        }
    }

    fn retain(self) -> InstOp {
        match self {
            Self::Arc(v) => InstOp::Retain(v),
            Self::Str(s) => InstOp::StrRetain(s),
        }
    }

    fn is_live(self, live: &HashSet<ValId>) -> bool {
        match self {
            Self::Arc(v) => live.contains(&v),
            Self::Str([lo, hi]) => live.contains(&lo) || live.contains(&hi),
        }
    }

    fn at(func: &IrFunc, slots: &[ValId], i: usize) -> Option<Self> {
        match func.val_types[slots[i].0 as usize] {
            IrType::ArcHandle => Some(Self::Arc(slots[i])),
            IrType::StrLo
                if slots
                    .get(i + 1)
                    .is_some_and(|hi| func.val_types[hi.0 as usize] == IrType::StrHi) =>
            {
                Some(Self::Str([slots[i], slots[i + 1]]))
            }
            _ => None,
        }
    }
}

/// Function arguments and local container reads borrow. Each ARC block parameter
/// owns one reference, acquired on its incoming edge.
pub fn pass_arc_elision(func: &mut IrFunc) {
    if !func.val_types.iter().any(|&ty| is_arc_or_str(ty)) {
        return;
    }
    let owned = collect_owned_and_insert_store_retains(func);
    let dom = DomTree::compute(func);
    let alias_parents = build_alias_map(func);
    let live_in = compute_backward_liveness(func, &dom, &alias_parents);
    insert_frontier_ops(func, &dom, &owned, &live_in);
}

fn collect_owned_and_insert_store_retains(func: &mut IrFunc) -> Vec<(ArcValue, BlockId)> {
    let mut owned = Vec::new();
    let params: Vec<_> = func.params.iter().map(|&(v, _, _)| v).collect();
    for (i, &(_, _, is_owned)) in func.params.iter().enumerate() {
        if is_owned && let Some(value) = ArcValue::at(func, &params, i) {
            owned.push((value, BlockId(0)));
        }
    }

    let num_blocks = func.blocks.len();
    for b in 0..num_blocks {
        let bb = BlockId(b as u32);
        let params = &func.blocks[b].params;
        owned.extend(
            (0..params.len()).filter_map(|i| ArcValue::at(func, params, i).map(|v| (v, bb))),
        );
        let old_insts = std::mem::take(&mut func.blocks[b].insts);
        let mut new_insts = Vec::with_capacity(old_insts.len());
        for iid in old_insts {
            let inst = func.insts[iid.0 as usize].clone();
            emit_store_retains(func, &inst.op, &mut new_insts);
            if let Some(res) = inst.result {
                if func.val_types[res.0 as usize].is_arc()
                    && matches!(
                        inst.op,
                        InstOp::ArrayNew { .. } | InstOp::MapNew { .. } | InstOp::ArcAlloc { .. }
                    )
                {
                    owned.push((ArcValue::Arc(res), bb));
                }
                match &inst.op {
                    InstOp::Call {
                        extra_rets,
                        ret_arc_mask,
                        ret_str_mask,
                        ..
                    } => {
                        let total = 1 + extra_rets.len();
                        let slot_val = |i: usize| {
                            if i == 0 {
                                res
                            } else {
                                extra_rets[i - 1]
                            }
                        };
                        for i in 0..total.min(64) {
                            if (ret_arc_mask & (1u64 << i)) != 0 {
                                owned.push((ArcValue::Arc(slot_val(i)), bb));
                            }
                            if i + 1 < total && (ret_str_mask & (1u64 << i)) != 0 {
                                owned.push((ArcValue::Str([slot_val(i), slot_val(i + 1)]), bb));
                            }
                        }
                    }
                    InstOp::LoadStr {
                        text,
                        len_val,
                    } if text.len() > lunaria_vm::SSO_MAX_LEN => {
                        owned.push((ArcValue::Str([res, *len_val]), bb));
                    }
                    InstOp::StrConcat {
                        hi_val,
                        ..
                    }
                    | InstOp::StrSlice {
                        hi_val,
                        ..
                    }
                    | InstOp::FmtFinish {
                        hi_val,
                        ..
                    } => {
                        owned.push((ArcValue::Str([res, *hi_val]), bb));
                    }
                    InstOp::CallHost {
                        extra_ret: Some(hi_val),
                        ..
                    } => {
                        owned.push((ArcValue::Str([res, *hi_val]), bb));
                    }
                    _ => {}
                }
            }
            new_insts.push(iid);
        }
        func.blocks[b].insts = new_insts;
    }

    owned
}

fn emit_store_retains(func: &mut IrFunc, op: &InstOp, out: &mut Vec<InstId>) {
    let mut push_retain = |v: ValId| {
        if func.val_types[v.0 as usize].is_arc() {
            let r = InstId(func.insts.len() as u32);
            func.insts.push(Inst {
                result: None,
                op: InstOp::Retain(v),
            });
            out.push(r);
        }
    };
    match op {
        InstOp::ArrayPush {
            vals,
            ..
        }
        | InstOp::ArrayStore {
            vals,
            ..
        } => {
            for &v in vals {
                push_retain(v);
            }
        }
        InstOp::ArrSet1 {
            val,
            ..
        }
        | InstOp::ArrSet1Raw {
            val,
            ..
        }
        | InstOp::StoreField {
            val,
            ..
        }
        | InstOp::StoreOff {
            val,
            ..
        }
        | InstOp::MapInsert {
            val,
            ..
        } => {
            push_retain(*val);
        }
        _ => {}
    }
}

fn is_arc_or_str(ty: IrType) -> bool {
    matches!(ty, IrType::ArcHandle | IrType::StrLo | IrType::StrHi)
}

fn build_alias_map(func: &IrFunc) -> HashMap<ValId, ValId> {
    let mut parents = HashMap::new();
    for inst in &func.insts {
        if let Some(dst) = inst.result {
            match &inst.op {
                InstOp::Copy(src)
                | InstOp::ArraySlice {
                    arr: src,
                    ..
                }
                | InstOp::ArrHdr {
                    arr: src,
                    ..
                }
                | InstOp::ElemAddr {
                    arr: src,
                    ..
                } => {
                    parents.insert(dst, *src);
                }
                InstOp::ArrayLoad {
                    arr: src,
                    extra_dsts,
                    ..
                } => {
                    for v in std::iter::once(dst).chain(extra_dsts.iter().copied()) {
                        if is_arc_or_str(func.val_types[v.0 as usize]) {
                            parents.insert(v, *src);
                        }
                    }
                }
                InstOp::ArrGet1 {
                    arr: src,
                    ..
                }
                | InstOp::ArrGet1Raw {
                    data_ptr: src,
                    ..
                }
                | InstOp::LoadField {
                    obj: src,
                    ..
                }
                | InstOp::LoadOff {
                    ptr: src,
                    ..
                }
                | InstOp::MapGet {
                    map: src,
                    ..
                } if is_arc_or_str(func.val_types[dst.0 as usize]) => {
                    parents.insert(dst, *src);
                }
                _ => {}
            }
        }
    }

    parents
}

fn compute_backward_liveness(
    func: &IrFunc,
    dom: &DomTree,
    alias_parents: &HashMap<ValId, ValId>,
) -> Vec<HashSet<ValId>> {
    let num_blocks = func.blocks.len();
    let mut defs: Vec<HashSet<ValId>> = vec![HashSet::new(); num_blocks];
    let mut uses: Vec<HashSet<ValId>> = vec![HashSet::new(); num_blocks];
    let record_use =
        |mut v: ValId, b: usize, defs: &[HashSet<ValId>], uses: &mut [HashSet<ValId>]| {
            loop {
                if !defs[b].contains(&v) {
                    uses[b].insert(v);
                }
                let Some(&parent) = alias_parents.get(&v) else {
                    break;
                };
                v = parent;
            }
        };
    for b in 0..num_blocks {
        for &p in &func.blocks[b].params {
            defs[b].insert(p);
        }
        for &iid in &func.blocks[b].insts {
            let inst = &func.insts[iid.0 as usize];
            regalloc::for_each_use(&inst.op, |v| {
                record_use(v, b, &defs, &mut uses);
            });
            if let Some(r) = inst.result {
                defs[b].insert(r);
            }
            match &inst.op {
                InstOp::Call {
                    extra_rets,
                    ..
                } => {
                    for &er in extra_rets {
                        defs[b].insert(er);
                    }
                }
                InstOp::CallHost {
                    extra_ret: Some(er),
                    ..
                } => {
                    defs[b].insert(*er);
                }
                InstOp::LoadStr {
                    len_val: v,
                    ..
                }
                | InstOp::StrConcat {
                    hi_val: v,
                    ..
                }
                | InstOp::StrSlice {
                    hi_val: v,
                    ..
                }
                | InstOp::FmtFinish {
                    hi_val: v,
                    ..
                } => {
                    defs[b].insert(*v);
                }
                _ => {}
            }
        }
        func.blocks[b].term.for_each_use(|v| {
            record_use(v, b, &defs, &mut uses);
        });
    }

    let mut live_in: Vec<HashSet<ValId>> = vec![HashSet::new(); num_blocks];
    let mut changed = true;
    while changed {
        changed = false;
        for &bb in dom.rpo.iter().rev() {
            let b = bb.0 as usize;
            let mut inn = uses[b].clone();
            let mut add_succ = |s: BlockId| {
                for &v in &live_in[s.0 as usize] {
                    if !defs[b].contains(&v) {
                        inn.insert(v);
                    }
                }
            };
            match &func.blocks[b].term {
                Terminator::Jump {
                    target,
                    ..
                } => add_succ(*target),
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
                    add_succ(*then_bb);
                    add_succ(*else_bb);
                }
                Terminator::Return {
                    ..
                }
                | Terminator::Unreachable => {}
            }
            if inn != live_in[b] {
                live_in[b] = inn;
                changed = true;
            }
        }
    }
    live_in
}

fn insert_frontier_ops(
    func: &mut IrFunc,
    dom: &DomTree,
    owned: &[(ArcValue, BlockId)],
    live_in: &[HashSet<ValId>],
) {
    let owned_values: HashSet<_> = owned.iter().map(|&(value, _)| value).collect();
    let edge_ops = |func: &IrFunc, bb: BlockId, target: Option<BlockId>, args: &[ValId]| {
        // `Return` has no target block params so we inspect `args` directly; `Jump`/`Branch`
        // edges inspect the target's params (which match `args` 1-to-1 in length and types).
        let slots = target.map_or(args, |t| &func.blocks[t.0 as usize].params);
        let live_at_target =
            |value: ArcValue| target.is_some_and(|t| value.is_live(&live_in[t.0 as usize]));
        let mut incoming = Vec::new();
        for i in 0..slots.len() {
            match ArcValue::at(func, slots, i) {
                Some(ArcValue::Arc(_)) => incoming.push(ArcValue::Arc(args[i])),
                Some(ArcValue::Str(_)) => incoming.push(ArcValue::Str([args[i], args[i + 1]])),
                None => {}
            }
        }
        let mut moved = HashSet::new();
        let mut ops = Vec::new();
        for value in incoming {
            if owned_values.contains(&value) && !live_at_target(value) && moved.insert(value) {
                continue;
            }
            ops.push(value.retain());
        }

        // A borrowed argument must be retained before its container can be released.
        for &(value, def_bb) in owned {
            let alive = bb == def_bb || value.is_live(&live_in[bb.0 as usize]);
            if alive
                && dom.dominates(def_bb, bb)
                && !live_at_target(value)
                && !moved.contains(&value)
            {
                ops.push(value.release());
            }
        }
        ops
    };

    let mut split_any = false;
    for &bb in &dom.rpo {
        match func.blocks[bb.0 as usize].term.clone() {
            Terminator::Return {
                vals,
            } => {
                for op in edge_ops(func, bb, None, &vals) {
                    func.push_inst(bb, None, op);
                }
            }
            Terminator::Jump {
                target,
                args,
            } => {
                for op in edge_ops(func, bb, Some(target), &args) {
                    func.push_inst(bb, None, op);
                }
            }
            Terminator::Branch {
                cond,
                mut then_bb,
                mut then_args,
                mut else_bb,
                mut else_args,
            } => {
                let mut then_ops = edge_ops(func, bb, Some(then_bb), &then_args);
                let mut else_ops = edge_ops(func, bb, Some(else_bb), &else_args);
                let has_retain = |ops: &[InstOp]| {
                    ops.iter().any(|op| matches!(op, InstOp::Retain(_) | InstOp::StrRetain(_)))
                };
                if !has_retain(&then_ops) && !has_retain(&else_ops) {
                    let same_release = |a: &InstOp, b: &InstOp| {
                        matches!(
                            (a, b),
                            (InstOp::Release(x), InstOp::Release(y)) if x == y
                        ) || matches!(
                            (a, b),
                            (InstOp::StrRelease(x), InstOp::StrRelease(y)) if x == y
                        )
                    };
                    let mut then_only = Vec::with_capacity(then_ops.len());
                    for op in then_ops {
                        if let Some(pos) = else_ops.iter().position(|e| same_release(e, &op)) {
                            else_ops.remove(pos);
                            func.push_inst(bb, None, op);
                        } else {
                            then_only.push(op);
                        }
                    }
                    then_ops = then_only;
                }
                let distinct = then_bb != else_bb;
                let then_single = distinct
                    && then_bb != BlockId(0)
                    && func.blocks[then_bb.0 as usize].preds.len() == 1;
                let else_single = distinct
                    && else_bb != BlockId(0)
                    && func.blocks[else_bb.0 as usize].preds.len() == 1;
                let updated = place_branch_edge_ops(
                    func,
                    then_ops,
                    &mut then_bb,
                    &mut then_args,
                    then_single,
                ) | place_branch_edge_ops(
                    func,
                    else_ops,
                    &mut else_bb,
                    &mut else_args,
                    else_single,
                );
                if updated {
                    split_any = true;
                    func.set_term(
                        bb,
                        Terminator::Branch {
                            cond,
                            then_bb,
                            then_args,
                            else_bb,
                            else_args,
                        },
                    );
                }
            }
            Terminator::BranchCmp {
                op,
                lhs,
                rhs,
                mut then_bb,
                mut then_args,
                mut else_bb,
                mut else_args,
            } => {
                let then_ops = edge_ops(func, bb, Some(then_bb), &then_args);
                let else_ops = edge_ops(func, bb, Some(else_bb), &else_args);
                let distinct = then_bb != else_bb;
                let then_single = distinct
                    && then_bb != BlockId(0)
                    && func.blocks[then_bb.0 as usize].preds.len() == 1;
                let else_single = distinct
                    && else_bb != BlockId(0)
                    && func.blocks[else_bb.0 as usize].preds.len() == 1;
                let updated = place_branch_edge_ops(
                    func,
                    then_ops,
                    &mut then_bb,
                    &mut then_args,
                    then_single,
                ) | place_branch_edge_ops(
                    func,
                    else_ops,
                    &mut else_bb,
                    &mut else_args,
                    else_single,
                );
                if updated {
                    split_any = true;
                    func.set_term(
                        bb,
                        Terminator::BranchCmp {
                            op,
                            lhs,
                            rhs,
                            then_bb,
                            then_args,
                            else_bb,
                            else_args,
                        },
                    );
                }
            }
            Terminator::Unreachable => {}
        }
    }
    if split_any {
        func.recompute_preds();
    }
}

fn place_branch_edge_ops(
    func: &mut IrFunc,
    ops: Vec<InstOp>,
    target: &mut BlockId,
    args: &mut Vec<ValId>,
    can_prepend_to_target: bool,
) -> bool {
    if ops.is_empty() {
        return false;
    }
    if can_prepend_to_target {
        let mut prefix = Vec::with_capacity(ops.len());
        for op in ops {
            let iid = InstId(func.insts.len() as u32);
            func.insts.push(Inst {
                result: None,
                op,
            });
            prefix.push(iid);
        }
        func.blocks[target.0 as usize].insts.splice(0..0, prefix);
        return false;
    }
    split_ops_edge(func, ops, target, args)
}

fn split_ops_edge(
    func: &mut IrFunc,
    ops: Vec<InstOp>,
    target: &mut BlockId,
    args: &mut Vec<ValId>,
) -> bool {
    if ops.is_empty() {
        return false;
    }
    let edge = func.new_block();
    for op in ops {
        func.push_inst(edge, None, op);
    }
    func.set_term(
        edge,
        Terminator::Jump {
            target: *target,
            args: std::mem::take(args),
        },
    );
    *target = edge;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::FnId;
    use crate::ir::{CmpOp, DEF_PARAM, IrType};

    #[test]
    fn p0_2_arc_elision_respects_dominance_and_retains_on_container_store() {
        let mut f = IrFunc::new(FnId(0), "arc_dom".into(), IrType::I64);
        let cond_p = f.new_val(IrType::Bool, DEF_PARAM);
        let outer = f.new_val(IrType::ArcHandle, DEF_PARAM);
        f.params.push((cond_p, IrType::Bool, false));
        f.params.push((outer, IrType::ArcHandle, false));

        let entry = f.new_block();
        let then_bb = f.new_block();
        let else_bb = f.new_block();
        let zero = f.push_inst(entry, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap();
        f.set_term(
            entry,
            Terminator::Branch {
                cond: cond_p,
                then_bb,
                then_args: vec![],
                else_bb,
                else_args: vec![],
            },
        );
        let inner = f
            .push_inst(
                then_bb,
                Some(IrType::ArcHandle),
                InstOp::ArrayNew {
                    elem_slots: 1,
                    arc_mask: 0,
                    str_mask: 0,
                },
            )
            .1
            .unwrap();
        f.push_inst(
            then_bb,
            None,
            InstOp::ArrayPush {
                arr: outer,
                vals: vec![inner],
            },
        );
        f.set_term(
            then_bb,
            Terminator::Return {
                vals: vec![zero],
            },
        );
        f.set_term(
            else_bb,
            Terminator::Return {
                vals: vec![zero],
            },
        );
        f.recompute_preds();

        pass_arc_elision(&mut f);
        let then_insts = &f.blocks[then_bb.0 as usize].insts;
        let retain_pos = then_insts
            .iter()
            .position(|&id| matches!(f.insts[id.0 as usize].op, InstOp::Retain(v) if v == inner))
            .expect("Retain(inner) in then_bb");
        let push_pos = then_insts
            .iter()
            .position(|&id| matches!(f.insts[id.0 as usize].op, InstOp::ArrayPush { .. }))
            .expect("ArrayPush in then_bb");
        let release_pos = then_insts
            .iter()
            .position(|&id| matches!(f.insts[id.0 as usize].op, InstOp::Release(v) if v == inner))
            .expect("Release(inner) in then_bb");
        assert!(
            retain_pos < push_pos && push_pos < release_pos,
            "expected Retain ({retain_pos}) < ArrayPush ({push_pos}) < Release ({release_pos})"
        );
        assert!(
            !f.blocks[else_bb.0 as usize]
                .insts
                .iter()
                .any(|&id| matches!(f.insts[id.0 as usize].op, InstOp::Release(_)))
        );
    }

    #[test]
    fn fused_branch_keeps_owned_arc_operand_live_to_the_terminator() {
        let mut f = IrFunc::new(FnId(0), "cmp_owned".into(), IrType::I64);
        let other = f.new_val(IrType::ArcHandle, DEF_PARAM);
        f.params.push((other, IrType::ArcHandle, false));

        let entry = f.new_block();
        let then_bb = f.new_block();
        let else_bb = f.new_block();
        let owned = f
            .push_inst(
                entry,
                Some(IrType::ArcHandle),
                InstOp::ArrayNew {
                    elem_slots: 1,
                    arc_mask: 0,
                    str_mask: 0,
                },
            )
            .1
            .unwrap();
        let (cmp_iid, cond) = f.push_inst(
            entry,
            Some(IrType::Bool),
            InstOp::Cmp {
                op: CmpOp::Eq,
                lhs: owned,
                rhs: other,
            },
        );
        f.set_term(
            entry,
            Terminator::Branch {
                cond: cond.unwrap(),
                then_bb,
                then_args: vec![],
                else_bb,
                else_args: vec![],
            },
        );
        let zero = f.push_inst(then_bb, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap();
        f.set_term(
            then_bb,
            Terminator::Return {
                vals: vec![zero],
            },
        );
        f.set_term(
            else_bb,
            Terminator::Return {
                vals: vec![zero],
            },
        );
        f.recompute_preds();

        crate::ir::opt::optimize(&mut f);

        assert!(matches!(
            f.blocks[entry.0 as usize].term,
            Terminator::BranchCmp {
                op: CmpOp::Eq,
                lhs,
                ..
            } if lhs == owned
        ));
        let entry_insts = &f.blocks[entry.0 as usize].insts;
        assert!(
            !entry_insts
                .iter()
                .any(|&id| matches!(f.insts[id.0 as usize].op, InstOp::Release(v) if v == owned)),
            "the fused branch still reads `owned`, so ARC must release it on the              successor edges, not before the terminator"
        );
        assert!(
            matches!(f.insts[cmp_iid.0 as usize].op, InstOp::Nop),
            "the materialized boolean must be dead after fusion"
        );
        assert!(
            f.insts.iter().any(|i| matches!(i.op, InstOp::Release(v) if v == owned)),
            "the owned array must still be released exactly once somewhere"
        );
    }

    #[test]
    fn arc_elision_retains_borrowed_param_when_returned() {
        let mut f = IrFunc::new(FnId(0), "ret_borrowed".into(), IrType::ArcHandle);
        let p = f.new_val(IrType::ArcHandle, DEF_PARAM);
        f.params.push((p, IrType::ArcHandle, false));
        let entry = f.new_block();
        f.set_term(
            entry,
            Terminator::Return {
                vals: vec![p],
            },
        );
        f.recompute_preds();

        pass_arc_elision(&mut f);
        let ops: Vec<&InstOp> =
            f.blocks[entry.0 as usize].insts.iter().map(|&id| &f.insts[id.0 as usize].op).collect();
        assert!(ops.iter().any(|op| matches!(op, InstOp::Retain(v) if *v == p)));
        assert!(!ops.iter().any(|op| matches!(op, InstOp::Release(_))));
    }
}
