//! Pass 4: Compile-Time ARC Elision (Borrow-by-Default).

use std::collections::{HashMap, HashSet};

use super::cfg::DomTree;
use crate::ir::{BlockId, Inst, InstId, InstOp, IrFunc, IrType, Terminator, ValId, regalloc};

#[derive(Copy, Clone, PartialEq, Eq)]
enum RelOp {
    Arc(ValId),
    Str([ValId; 2]),
}

impl RelOp {
    fn into_inst(self) -> InstOp {
        match self {
            Self::Arc(v) => InstOp::Release(v),
            Self::Str(s) => InstOp::StrRelease(s),
        }
    }
}

struct OwnedSet {
    vals: Vec<(ValId, BlockId)>,
    strs: Vec<([ValId; 2], BlockId)>,
    borrowed_params: HashSet<ValId>,
    borrowed_str_params: HashSet<[ValId; 2]>,
}

/// Inserts minimal `Retain`/`Release` instructions under the Borrow-by-Default ABI:
/// - Function params are borrowed (`owned = false`): no `Release` on return; `Retain` only if returned.
/// - Storing an ARC handle into a container (`ArrayPush`, `ArrSet1`, `ArrSet1Raw`, `StoreField`, `StoreOff`)
///   emits `Retain` so the container owns a strong reference.
/// - Local allocations (`ArrayNew`, `ArcAlloc`) and owned call returns are owned (`owned = true`):
///   `Release` before every `Return`/liveness frontier that is **dominated** by the allocation's defining block
///   and does not move that value out (P0-2).
pub fn pass_arc_elision(func: &mut IrFunc) {
    let mut dom = DomTree::compute(func);
    let mut owned = collect_owned_and_insert_store_retains(func);
    if owned.vals.is_empty()
        && owned.strs.is_empty()
        && owned.borrowed_params.is_empty()
        && owned.borrowed_str_params.is_empty()
    {
        return;
    }

    propagate_owned_merge_params(func, &dom, &mut owned);
    let mut alias_parents = build_alias_map(func, &dom, &owned);
    while promote_escaping_merge_aliases(func, &mut dom, &mut owned, &alias_parents) {
        propagate_owned_merge_params(func, &dom, &mut owned);
        alias_parents = build_alias_map(func, &dom, &owned);
    }
    let live_in = compute_backward_liveness(func, &dom, &alias_parents);
    insert_frontier_releases(func, &dom, &owned, &alias_parents, &live_in);
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
enum EdgeSlot {
    Jump,
    Then,
    Else,
}

fn block_incoming_edges(func: &IrFunc, bb: BlockId) -> Vec<(BlockId, EdgeSlot, &[ValId])> {
    let preds = &func.blocks[bb.0 as usize].preds;
    let mut incoming = Vec::with_capacity(preds.len());
    for &p in preds {
        match &func.blocks[p.0 as usize].term {
            Terminator::Jump {
                target,
                args,
            } if *target == bb => incoming.push((p, EdgeSlot::Jump, args.as_slice())),
            Terminator::Branch {
                then_bb,
                then_args,
                else_bb,
                else_args,
                ..
            }
            | Terminator::BranchCmp {
                then_bb,
                then_args,
                else_bb,
                else_args,
                ..
            } => {
                if *then_bb == bb {
                    incoming.push((p, EdgeSlot::Then, then_args.as_slice()));
                }
                if *else_bb == bb {
                    incoming.push((p, EdgeSlot::Else, else_args.as_slice()));
                }
            }
            _ => {}
        }
    }
    incoming
}

fn block_incoming_args(func: &IrFunc, bb: BlockId) -> Vec<&[ValId]> {
    block_incoming_edges(func, bb).into_iter().map(|(_, _, args)| args).collect()
}

fn promote_escaping_merge_aliases(
    func: &mut IrFunc,
    dom: &mut DomTree,
    owned: &mut OwnedSet,
    alias_parents: &HashMap<ValId, Vec<ValId>>,
) -> bool {
    let owned_vals: HashSet<ValId> = owned.vals.iter().map(|&(v, _)| v).collect();
    let owned_strs: HashSet<[ValId; 2]> = owned.strs.iter().map(|&(s, _)| s).collect();
    let mut val_def_bb: HashMap<ValId, BlockId> = HashMap::new();
    for &(v, db) in &owned.vals {
        val_def_bb.insert(v, db);
    }
    for &([lo, hi], db) in &owned.strs {
        val_def_bb.insert(lo, db);
        val_def_bb.insert(hi, db);
    }
    let live_in = compute_backward_liveness(func, dom, alias_parents);

    let mut edge_retains: Vec<(BlockId, EdgeSlot, InstOp)> = Vec::new();
    let mut new_vals: Vec<(ValId, BlockId)> = Vec::new();
    let mut new_strs: Vec<([ValId; 2], BlockId)> = Vec::new();

    for &bb in &dom.rpo {
        let block = &func.blocks[bb.0 as usize];
        if block.params.is_empty() || block.preds.is_empty() {
            continue;
        }
        if block.preds.iter().any(|&p| dom.dominates(bb, p)) {
            continue;
        }
        let incoming = block_incoming_edges(func, bb);
        if incoming.is_empty() {
            continue;
        }
        let nparams = block.params.len();
        let has_nondom_alias = |v: ValId| -> bool {
            alias_roots(v, alias_parents)
                .into_iter()
                .any(|r| val_def_bb.get(&r).is_some_and(|&db| !dom.dominates(db, bb)))
        };
        for i in 0..nparams {
            let p = block.params[i];
            if func.val_types[p.0 as usize].is_arc() && !owned_vals.contains(&p) {
                let needs_promote = incoming.iter().any(|(_, _, args)| {
                    args.get(i).is_some_and(|&a| owned_vals.contains(&a) || has_nondom_alias(a))
                });
                if needs_promote {
                    new_vals.push((p, bb));
                    for &(pred, slot, args) in &incoming {
                        if let Some(&arg) = args.get(i)
                            && (!owned_vals.contains(&arg) || live_in[bb.0 as usize].contains(&arg))
                        {
                            edge_retains.push((pred, slot, InstOp::Retain(arg)));
                        }
                    }
                }
            }
            if i + 1 < nparams {
                let pair = [p, block.params[i + 1]];
                if func.val_types[pair[0].0 as usize] == IrType::StrLo
                    && func.val_types[pair[1].0 as usize] == IrType::StrHi
                    && !owned_strs.contains(&pair)
                {
                    let needs_promote = incoming.iter().any(|(_, _, args)| {
                        args.get(i).zip(args.get(i + 1)).is_some_and(|(&lo, &hi)| {
                            owned_strs.contains(&[lo, hi]) || has_nondom_alias(lo)
                        })
                    });
                    if needs_promote {
                        new_strs.push((pair, bb));
                        for &(pred, slot, args) in &incoming {
                            if let Some((&lo, &hi)) = args.get(i).zip(args.get(i + 1))
                                && (!owned_strs.contains(&[lo, hi])
                                    || live_in[bb.0 as usize].contains(&lo))
                            {
                                edge_retains.push((pred, slot, InstOp::StrRetain([lo, hi])));
                            }
                        }
                    }
                }
            }
        }
    }

    if new_vals.is_empty() && new_strs.is_empty() {
        return false;
    }
    owned.vals.extend(new_vals);
    owned.strs.extend(new_strs);

    let mut grouped: HashMap<(BlockId, EdgeSlot), Vec<InstOp>> = HashMap::new();
    for (pred, slot, op) in edge_retains {
        grouped.entry((pred, slot)).or_default().push(op);
    }
    let mut split_any = false;
    for b in 0..func.blocks.len() {
        let bb = BlockId(b as u32);
        if let Some(ops) = grouped.remove(&(bb, EdgeSlot::Jump)) {
            for op in ops {
                func.push_inst(bb, None, op);
            }
        }
        let then_ops = grouped.remove(&(bb, EdgeSlot::Then)).unwrap_or_default();
        let else_ops = grouped.remove(&(bb, EdgeSlot::Else)).unwrap_or_default();
        if then_ops.is_empty() && else_ops.is_empty() {
            continue;
        }
        match func.blocks[b].term.clone() {
            Terminator::Branch {
                cond,
                mut then_bb,
                mut then_args,
                mut else_bb,
                mut else_args,
            } => {
                if split_ops_edge(func, then_ops, &mut then_bb, &mut then_args)
                    | split_ops_edge(func, else_ops, &mut else_bb, &mut else_args)
                {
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
                if split_ops_edge(func, then_ops, &mut then_bb, &mut then_args)
                    | split_ops_edge(func, else_ops, &mut else_bb, &mut else_args)
                {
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
            Terminator::Jump {
                ..
            }
            | Terminator::Return {
                ..
            }
            | Terminator::Unreachable => {}
        }
    }
    if split_any {
        func.recompute_preds();
        *dom = DomTree::compute(func);
    }
    true
}

fn propagate_owned_merge_params(func: &IrFunc, dom: &DomTree, owned: &mut OwnedSet) {
    let mut owned_vals: HashSet<ValId> = owned.vals.iter().map(|&(v, _)| v).collect();
    let mut owned_strs: HashSet<[ValId; 2]> = owned.strs.iter().map(|&(s, _)| s).collect();

    for &bb in &dom.rpo {
        let block = &func.blocks[bb.0 as usize];
        if block.params.is_empty() || block.preds.is_empty() {
            continue;
        }
        // Only propagate across acyclic merge points (not loop headers).
        if block.preds.iter().any(|&p| dom.dominates(bb, p)) {
            continue;
        }
        let incoming = block_incoming_args(func, bb);
        if incoming.is_empty() {
            continue;
        }
        let nparams = block.params.len();
        for i in 0..nparams {
            let p = block.params[i];
            if func.val_types[p.0 as usize].is_arc()
                && incoming.iter().all(|args| args.get(i).is_some_and(|v| owned_vals.contains(v)))
                && owned_vals.insert(p)
            {
                owned.vals.push((p, bb));
            }
            if i + 1 < nparams {
                let pair = [p, block.params[i + 1]];
                if incoming.iter().all(|args| {
                    args.get(i)
                        .zip(args.get(i + 1))
                        .is_some_and(|(&lo, &hi)| owned_strs.contains(&[lo, hi]))
                }) && owned_strs.insert(pair)
                {
                    owned.strs.push((pair, bb));
                }
            }
        }
    }
}

fn collect_owned_and_insert_store_retains(func: &mut IrFunc) -> OwnedSet {
    let mut vals: Vec<(ValId, BlockId)> = Vec::new();
    let mut strs: Vec<([ValId; 2], BlockId)> = Vec::new();
    let mut borrowed_params: HashSet<ValId> = HashSet::new();
    let mut borrowed_str_params: HashSet<[ValId; 2]> = HashSet::new();

    for (i, &(v, ty, owned)) in func.params.iter().enumerate() {
        if ty.is_arc() {
            if owned {
                vals.push((v, BlockId(0)));
            } else {
                borrowed_params.insert(v);
            }
        } else if ty == IrType::StrLo
            && !owned
            && let Some(&(hi, IrType::StrHi, false)) = func.params.get(i + 1)
        {
            borrowed_str_params.insert([v, hi]);
        }
    }

    let num_blocks = func.blocks.len();
    for b in 0..num_blocks {
        let bb = BlockId(b as u32);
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
                    vals.push((res, bb));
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
                                vals.push((slot_val(i), bb));
                            }
                            if i + 1 < total && (ret_str_mask & (1u64 << i)) != 0 {
                                strs.push(([slot_val(i), slot_val(i + 1)], bb));
                            }
                        }
                    }
                    InstOp::LoadStr {
                        text,
                        len_val,
                    } if text.len() > lunaria_vm::SSO_MAX_LEN => {
                        strs.push(([res, *len_val], bb));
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
                        strs.push(([res, *hi_val], bb));
                    }
                    InstOp::CallHost {
                        extra_ret: Some(hi_val),
                        ..
                    } => {
                        strs.push(([res, *hi_val], bb));
                    }
                    _ => {}
                }
            }
            new_insts.push(iid);
        }
        func.blocks[b].insts = new_insts;
    }

    OwnedSet {
        vals,
        strs,
        borrowed_params,
        borrowed_str_params,
    }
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

fn push_alias_parent(parents: &mut HashMap<ValId, Vec<ValId>>, dst: ValId, src: ValId) -> bool {
    if dst == src {
        return false;
    }
    let list = parents.entry(dst).or_default();
    if list.contains(&src) {
        return false;
    }
    list.push(src);
    true
}

fn build_alias_map(func: &IrFunc, dom: &DomTree, owned: &OwnedSet) -> HashMap<ValId, Vec<ValId>> {
    let mut parents: HashMap<ValId, Vec<ValId>> = HashMap::new();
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
                    push_alias_parent(&mut parents, dst, *src);
                }
                InstOp::ArrayLoad {
                    arr: src,
                    extra_dsts,
                    ..
                } => {
                    for v in std::iter::once(dst).chain(extra_dsts.iter().copied()) {
                        if is_arc_or_str(func.val_types[v.0 as usize]) {
                            push_alias_parent(&mut parents, v, *src);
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
                    push_alias_parent(&mut parents, dst, *src);
                }
                _ => {}
            }
        }
    }

    let mut owned_slots: HashSet<ValId> = HashSet::new();
    let mut val_def_bb: HashMap<ValId, BlockId> = HashMap::new();
    for &(v, def_bb) in &owned.vals {
        owned_slots.insert(v);
        val_def_bb.insert(v, def_bb);
    }
    for &([lo, hi], def_bb) in &owned.strs {
        owned_slots.insert(lo);
        owned_slots.insert(hi);
        val_def_bb.insert(lo, def_bb);
        val_def_bb.insert(hi, def_bb);
    }
    for &v in &owned.borrowed_params {
        val_def_bb.insert(v, BlockId(0));
    }
    for &[lo, hi] in &owned.borrowed_str_params {
        val_def_bb.insert(lo, BlockId(0));
        val_def_bb.insert(hi, BlockId(0));
    }

    // Propagate alias roots through block parameters (e.g., hit/miss merges in map/field loads)
    // when the borrowed container dominates the merge block.
    let mut changed = true;
    while changed {
        changed = false;
        for &bb in &dom.rpo {
            let block = &func.blocks[bb.0 as usize];
            if block.params.is_empty() || block.preds.is_empty() {
                continue;
            }
            let incoming = block_incoming_args(func, bb);
            for args in incoming {
                for (i, &param) in block.params.iter().enumerate() {
                    if owned_slots.contains(&param) {
                        continue;
                    }
                    if let Some(&arg) = args.get(i) {
                        for root in alias_roots(arg, &parents) {
                            if val_def_bb.get(&root).is_none_or(|&def_bb| dom.dominates(def_bb, bb))
                                && push_alias_parent(&mut parents, param, root)
                            {
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
    }

    parents
}

fn alias_roots(start: ValId, parents: &HashMap<ValId, Vec<ValId>>) -> Vec<ValId> {
    if !parents.contains_key(&start) {
        return Vec::new();
    }
    let mut stack = vec![start];
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    while let Some(v) = stack.pop() {
        if !seen.insert(v) {
            continue;
        }
        match parents.get(&v) {
            Some(ps) if !ps.is_empty() => {
                for &p in ps {
                    stack.push(p);
                }
            }
            _ if v != start => {
                roots.push(v);
            }
            _ => {}
        }
    }
    roots
}

fn compute_backward_liveness(
    func: &IrFunc,
    dom: &DomTree,
    alias_parents: &HashMap<ValId, Vec<ValId>>,
) -> Vec<HashSet<ValId>> {
    let num_blocks = func.blocks.len();
    let mut defs: Vec<HashSet<ValId>> = vec![HashSet::new(); num_blocks];
    let mut uses: Vec<HashSet<ValId>> = vec![HashSet::new(); num_blocks];
    let record_use = |v: ValId, b: usize, defs: &[HashSet<ValId>], uses: &mut [HashSet<ValId>]| {
        if !defs[b].contains(&v) {
            uses[b].insert(v);
        }
        for root in alias_roots(v, alias_parents) {
            if !defs[b].contains(&root) {
                uses[b].insert(root);
            }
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

fn insert_frontier_releases(
    func: &mut IrFunc,
    dom: &DomTree,
    owned: &OwnedSet,
    alias_parents: &HashMap<ValId, Vec<ValId>>,
    live_in: &[HashSet<ValId>],
) {
    let num_blocks = func.blocks.len();
    let collect_edge_releases = |bb: BlockId,
                                 target: Option<BlockId>,
                                 args: &[ValId]|
     -> Vec<RelOp> {
        let b = bb.0 as usize;
        let mut esc = HashSet::with_capacity(args.len());
        for &v in args {
            esc.insert(v);
        }
        let mut ops = Vec::new();
        for &(ov, def_bb) in &owned.vals {
            let alive_in_bb = bb == def_bb || live_in[b].contains(&ov);
            let live_at_target = target.is_some_and(|t| live_in[t.0 as usize].contains(&ov));
            if dom.dominates(def_bb, bb) && alive_in_bb && !live_at_target && !esc.contains(&ov) {
                ops.push(RelOp::Arc(ov));
            }
        }
        for &(sv, def_bb) in &owned.strs {
            let alive_in_bb = bb == def_bb || live_in[b].contains(&sv[0]);
            let live_at_target = target.is_some_and(|t| live_in[t.0 as usize].contains(&sv[0]));
            if dom.dominates(def_bb, bb) && alive_in_bb && !live_at_target && !esc.contains(&sv[0])
            {
                ops.push(RelOp::Str(sv));
            }
        }
        ops
    };

    let mut split_any = false;
    for b in 0..num_blocks {
        let bb = BlockId(b as u32);
        match func.blocks[b].term.clone() {
            Terminator::Return {
                vals,
            } => {
                let returned: HashSet<ValId> = vals.iter().copied().collect();
                for &rv in &returned {
                    if owned.borrowed_params.contains(&rv) {
                        func.push_inst(bb, None, InstOp::Retain(rv));
                    }
                }
                for pair in vals.windows(2) {
                    let [lo, hi] = [pair[0], pair[1]];
                    if func.val_types[lo.0 as usize] == IrType::StrLo
                        && func.val_types[hi.0 as usize] == IrType::StrHi
                        && (owned.borrowed_str_params.contains(&[lo, hi])
                            || alias_parents.contains_key(&lo))
                    {
                        func.push_inst(bb, None, InstOp::StrRetain([lo, hi]));
                    }
                }
                for op in collect_edge_releases(bb, None, &vals) {
                    func.push_inst(bb, None, op.into_inst());
                }
            }
            Terminator::Jump {
                target,
                args,
            } => {
                for op in collect_edge_releases(bb, Some(target), &args) {
                    func.push_inst(bb, None, op.into_inst());
                }
            }
            Terminator::Branch {
                cond,
                mut then_bb,
                mut then_args,
                mut else_bb,
                mut else_args,
            } => {
                let then_rels = collect_edge_releases(bb, Some(then_bb), &then_args);
                let else_rels = collect_edge_releases(bb, Some(else_bb), &else_args);
                let mut then_only = Vec::new();
                let mut else_only = Vec::new();
                for &op in &then_rels {
                    if else_rels.contains(&op) {
                        func.push_inst(bb, None, op.into_inst());
                    } else {
                        then_only.push(op);
                    }
                }
                for &op in &else_rels {
                    if !then_rels.contains(&op) {
                        else_only.push(op);
                    }
                }
                let updated = split_release_edge(func, then_only, &mut then_bb, &mut then_args)
                    | split_release_edge(func, else_only, &mut else_bb, &mut else_args);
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
                // Unlike `Branch`, this terminator reads `lhs`/`rhs` itself, so every
                // release collected here belongs on an outgoing edge: a release emitted
                // as an instruction in `bb` would run before the compare reads it. When
                // both edges need the same release, each gets its own trampoline.
                let then_only = collect_edge_releases(bb, Some(then_bb), &then_args);
                let else_only = collect_edge_releases(bb, Some(else_bb), &else_args);
                let updated = split_release_edge(func, then_only, &mut then_bb, &mut then_args)
                    | split_release_edge(func, else_only, &mut else_bb, &mut else_args);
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

fn split_release_edge(
    func: &mut IrFunc,
    rels: Vec<RelOp>,
    target: &mut BlockId,
    args: &mut Vec<ValId>,
) -> bool {
    split_ops_edge(func, rels.into_iter().map(RelOp::into_inst).collect(), target, args)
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
