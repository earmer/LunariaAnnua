//! Four optimization passes over the flat SSA IR:
//! 1. **SROA + In-Place Array-Element Forwarding** (`pass_sroa`)
//! 2. **Array Header LICM** (`pass_array_licm`)
//! 3. **Redundant Bounds-Check Hoisting & Elimination** (`pass_bce`)
//! 4. **Compile-Time ARC Elision (Borrow-by-Default)** (`pass_arc_elision`)

use std::collections::{HashMap, HashSet};

use lunaria_syntax::BinOp;

use super::{BlockId, DEF_PARAM, InstId, InstOp, IrFunc, IrType, Terminator, ValId};

/// Runs all 4 optimization passes in order on `func`.
pub fn optimize(func: &mut IrFunc) {
    func.recompute_preds();
    pass_sroa(func);
    pass_array_licm(func);
    pass_bce(func);
    pass_arc_elision(func);
}

// ---------------------------------------------------------------------------
// Dominators (Cooper-Harvey-Kennedy iterative algorithm)
// ---------------------------------------------------------------------------

struct DomTree {
    rpo: Vec<BlockId>,
    idom: Vec<usize>, // indexed by BlockId.0; sentinel = usize::MAX
}

impl DomTree {
    fn compute(func: &IrFunc) -> Self {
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

    fn dominates(&self, a: BlockId, b: BlockId) -> bool {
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
struct NaturalLoop {
    _header: BlockId,
    preheader: Option<BlockId>,
    body: HashSet<BlockId>,
}

fn find_natural_loops(func: &IrFunc, dom: &DomTree) -> Vec<NaturalLoop> {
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
                _header: header,
                preheader,
                body,
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Pass 1: SROA (Scalar Replacement of Aggregates) & Copy Forwarding
// ---------------------------------------------------------------------------

/// Replaces `FieldGet(StructInit(fields), off)` and `FieldGet(FieldSet(base, k, v), off)`
/// with direct scalar `ValId`s, and eliminates dead `StructInit` / `FieldSet` instructions.
pub fn pass_sroa(func: &mut IrFunc) {
    // Map each Struct ValId -> Vec<ValId> of its scalar fields (if known).
    let mut struct_fields: HashMap<ValId, Vec<ValId>> = HashMap::new();
    let mut replacements: HashMap<ValId, ValId> = HashMap::new();

    let rpo = func.rpo();
    for &bb in &rpo {
        let insts = func.blocks[bb.0 as usize].insts.clone();
        for iid in insts {
            let inst = func.insts[iid.0 as usize].clone();
            match inst.op {
                InstOp::StructInit {
                    ref fields,
                    ..
                } => {
                    if let Some(res) = inst.result {
                        let resolved: Vec<ValId> =
                            fields.iter().map(|&v| resolve_val(v, &replacements)).collect();
                        struct_fields.insert(res, resolved);
                    }
                }
                InstOp::FieldSet {
                    base,
                    slot_off,
                    val,
                } => {
                    let base = resolve_val(base, &replacements);
                    let val = resolve_val(val, &replacements);
                    if let Some(mut fields) = struct_fields.get(&base).cloned()
                        && (slot_off as usize) < fields.len()
                    {
                        fields[slot_off as usize] = val;
                        if let Some(res) = inst.result {
                            struct_fields.insert(res, fields);
                        }
                    }
                }
                InstOp::FieldGet {
                    base,
                    slot_off,
                } => {
                    let base = resolve_val(base, &replacements);
                    if let Some(fields) = struct_fields.get(&base)
                        && (slot_off as usize) < fields.len()
                        && let Some(res) = inst.result
                    {
                        replacements.insert(res, fields[slot_off as usize]);
                        func.insts[iid.0 as usize].op = InstOp::Nop;
                    }
                }
                InstOp::Copy(v) => {
                    let v = resolve_val(v, &replacements);
                    if let Some(res) = inst.result {
                        if let Some(fields) = struct_fields.get(&v).cloned() {
                            struct_fields.insert(res, fields);
                        }
                        replacements.insert(res, v);
                        func.insts[iid.0 as usize].op = InstOp::Nop;
                    }
                }
                _ => {}
            }
        }
    }

    if !replacements.is_empty() {
        rewrite_all_uses(func, &replacements);
    }

    // Dead-code eliminate unused StructInit / FieldSet (now that all FieldGets were forwarded).
    let mut used = vec![false; func.val_types.len()];
    for b in &func.blocks {
        for &iid in &b.insts {
            super::regalloc::for_each_use(&func.insts[iid.0 as usize].op, |u| {
                used[u.0 as usize] = true;
            });
        }
        match &b.term {
            Terminator::Jump {
                args,
                ..
            } => {
                for &a in args {
                    used[a.0 as usize] = true;
                }
            }
            Terminator::Branch {
                cond,
                then_args,
                else_args,
                ..
            } => {
                used[cond.0 as usize] = true;
                for &a in then_args.iter().chain(else_args.iter()) {
                    used[a.0 as usize] = true;
                }
            }
            Terminator::Return {
                vals,
            } => {
                for &v in vals {
                    used[v.0 as usize] = true;
                }
            }
            Terminator::Unreachable => {}
        }
    }
    for inst in &mut func.insts {
        if matches!(inst.op, InstOp::StructInit { .. } | InstOp::FieldSet { .. })
            && inst.result.is_some_and(|r| !used[r.0 as usize])
        {
            inst.op = InstOp::Nop;
        }
    }
}

fn resolve_val(mut v: ValId, map: &HashMap<ValId, ValId>) -> ValId {
    while let Some(&next) = map.get(&v) {
        if next == v {
            break;
        }
        v = next;
    }
    v
}

// ---------------------------------------------------------------------------
// Pass 2: Array Header LICM
// ---------------------------------------------------------------------------

/// Hoists `(data_ptr, len) = ArrHdr(arr)` to loop preheaders when `arr` is
/// loop-invariant and no `ArrayPush` or call taking `arr` occurs in the loop.
pub fn pass_array_licm(func: &mut IrFunc) {
    let dom = DomTree::compute(func);
    let loops = find_natural_loops(func, &dom);

    for lp in loops {
        let Some(preheader) = lp.preheader else {
            continue;
        };

        // Hoist loop-invariant ConstI64 instructions to the loop preheader (and deduplicate by value).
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
            continue;
        }

        // Filter to loop-invariant arrays.
        let mut hoisted: HashMap<ValId, (ValId /* data_ptr */, ValId /* len */)> = HashMap::new();
        for arr in candidate_arrays {
            // Check loop-invariance: defined outside loop body (or function param).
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
            continue;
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
                        let bc = InstId(func.insts.len() as u32);
                        func.insts.push(super::Inst {
                            result: None,
                            op: InstOp::BoundsCheck {
                                idx,
                                len,
                            },
                        });
                        new_insts.push(bc);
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
                        let bc = InstId(func.insts.len() as u32);
                        func.insts.push(super::Inst {
                            result: None,
                            op: InstOp::BoundsCheck {
                                idx,
                                len,
                            },
                        });
                        new_insts.push(bc);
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
                        let bc = InstId(func.insts.len() as u32);
                        func.insts.push(super::Inst {
                            result: None,
                            op: InstOp::BoundsCheck {
                                idx,
                                len,
                            },
                        });
                        new_insts.push(bc);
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
}

// ---------------------------------------------------------------------------
// Pass 3: Redundant Bounds-Check Hoisting & Elimination (BCE)
// ---------------------------------------------------------------------------

/// Eliminates:
/// 1. Dominated duplicate `BoundsCheck(idx, len)` (same SSA `ValId`s).
/// 2. Bitmask-bounded `BoundsCheck(x & K, len)` inside a loop -> hoists single `BoundsCheck(K, len)` to preheader.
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
        // Collect checks from immediate dominator chain.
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

// ---------------------------------------------------------------------------
// Pass 4: Compile-Time ARC Elision (Borrow-by-Default)
// ---------------------------------------------------------------------------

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
    let hdr = &func.blocks[lp._header.0 as usize];
    // Post-tested loop (header has no early exit before body ops, i.e., branch is at end of body).
    if lp.body.len() == 1 {
        return true;
    }
    // Pre-tested loop: check `Cmp(LtI64|LeI64, param0, ConstI64(limit))` where `preheader` passes `ConstI64(init)`.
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
            super::CmpOp::LtI64 => init_k < limit_k,
            super::CmpOp::LeI64 => init_k <= limit_k,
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

/// Inserts minimal `Retain`/`Release` instructions under the Borrow-by-Default ABI:
/// - Function params are borrowed (`owned = false`): no `Release` on return; `Retain` only if returned.
/// - Storing an ARC handle into a container (`ArrayPush`, `ArrSet1`, `ArrSet1Raw`, `StoreField`, `StoreOff`)
///   emits `Retain` so the container owns a strong reference.
/// - Local allocations (`ArrayNew`, `ArcAlloc`) and owned call returns are owned (`owned = true`):
///   `Release` before every `Return` that is **dominated** by the allocation's defining block
///   and does not move that value out (P0-2).
pub fn pass_arc_elision(func: &mut IrFunc) {
    let dom = DomTree::compute(func);
    let mut owned_vals: Vec<(ValId, BlockId)> = Vec::new();
    let mut owned_strs: Vec<([ValId; 2], BlockId)> = Vec::new();
    let mut borrowed_params: HashSet<ValId> = HashSet::new();

    for &(v, ty, owned) in &func.params {
        if ty.is_arc() {
            if owned {
                owned_vals.push((v, BlockId(0)));
            } else {
                borrowed_params.insert(v);
            }
        }
    }

    // 1. Collect owned allocations with their defining blocks, and insert Retain before container stores.
    let num_blocks = func.blocks.len();
    for b in 0..num_blocks {
        let bb = BlockId(b as u32);
        let old_insts = std::mem::take(&mut func.blocks[b].insts);
        let mut new_insts = Vec::with_capacity(old_insts.len());
        for iid in old_insts {
            let inst = func.insts[iid.0 as usize].clone();
            // Emit Retain when storing an ARC handle into a container/field.
            match &inst.op {
                InstOp::ArrayPush {
                    vals,
                    ..
                } => {
                    for &v in vals {
                        if func.val_types[v.0 as usize].is_arc() {
                            let r = InstId(func.insts.len() as u32);
                            func.insts.push(super::Inst {
                                result: None,
                                op: InstOp::Retain(v),
                            });
                            new_insts.push(r);
                        }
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
                } if func.val_types[val.0 as usize].is_arc() => {
                    let r = InstId(func.insts.len() as u32);
                    func.insts.push(super::Inst {
                        result: None,
                        op: InstOp::Retain(*val),
                    });
                    new_insts.push(r);
                }
                InstOp::ArrayStore {
                    vals,
                    ..
                } => {
                    for &v in vals {
                        if func.val_types[v.0 as usize].is_arc() {
                            let r = InstId(func.insts.len() as u32);
                            func.insts.push(super::Inst {
                                result: None,
                                op: InstOp::Retain(v),
                            });
                            new_insts.push(r);
                        }
                    }
                }
                _ => {}
            }
            if let Some(res) = inst.result {
                if func.val_types[res.0 as usize].is_arc()
                    && matches!(
                        inst.op,
                        InstOp::ArrayNew { .. }
                            | InstOp::MapNew { .. }
                            | InstOp::ArcAlloc { .. }
                            | InstOp::Call { .. }
                    )
                {
                    owned_vals.push((res, bb));
                }
                match &inst.op {
                    InstOp::LoadStr {
                        text,
                        len_val,
                    } if text.len() > lunaria_vm::SSO_MAX_LEN => {
                        owned_strs.push(([res, *len_val], bb));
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
                        owned_strs.push(([res, *hi_val], bb));
                    }
                    InstOp::CallHost {
                        extra_ret: Some(hi_val),
                        ..
                    } => {
                        owned_strs.push(([res, *hi_val], bb));
                    }
                    _ => {}
                }
            }
            new_insts.push(iid);
        }
        func.blocks[b].insts = new_insts;
    }

    if owned_vals.is_empty() && owned_strs.is_empty() && borrowed_params.is_empty() {
        return;
    }

    // 2. Build alias map (`Copy`, `ArraySlice`) and compute backward CFG liveness so every owned
    //    handle/string is released exactly once at the liveness frontier (including Branch exits)
    //    and never released while an escaping alias or slice is still live.
    let mut alias_parent: HashMap<ValId, ValId> = HashMap::new();
    for inst in &func.insts {
        if let Some(dst) = inst.result {
            match inst.op {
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
                    alias_parent.insert(dst, src);
                }
                InstOp::ArrayLoad {
                    arr: src,
                    ..
                }
                | InstOp::ArrGet1 {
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
                } if func.val_types[dst.0 as usize].is_arc() => {
                    alias_parent.insert(dst, src);
                }
                _ => {}
            }
        }
    }
    let alias_root = |mut v: ValId| -> ValId {
        let mut steps = 0;
        while let Some(&p) = alias_parent.get(&v) {
            if p == v || steps >= alias_parent.len() {
                break;
            }
            v = p;
            steps += 1;
        }
        v
    };

    let mut defs: Vec<HashSet<ValId>> = vec![HashSet::new(); num_blocks];
    let mut uses: Vec<HashSet<ValId>> = vec![HashSet::new(); num_blocks];
    for b in 0..num_blocks {
        for &p in &func.blocks[b].params {
            defs[b].insert(p);
        }
        for &iid in &func.blocks[b].insts {
            let inst = &func.insts[iid.0 as usize];
            super::regalloc::for_each_use(&inst.op, |v| {
                for cand in [v, alias_root(v)] {
                    if !defs[b].contains(&cand) {
                        uses[b].insert(cand);
                    }
                }
            });
            if let Some(r) = inst.result {
                defs[b].insert(r);
            }
        }
        func.blocks[b].term.for_each_use(|v| {
            for cand in [v, alias_root(v)] {
                if !defs[b].contains(&cand) {
                    uses[b].insert(cand);
                }
            }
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

    let escaping_set = |vals: &[ValId]| -> HashSet<ValId> {
        let mut s = HashSet::with_capacity(vals.len() * 2);
        for &v in vals {
            s.insert(v);
            s.insert(alias_root(v));
        }
        s
    };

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

    let collect_edge_releases = |bb: BlockId,
                                 target: Option<BlockId>,
                                 args: &[ValId]|
     -> Vec<RelOp> {
        let b = bb.0 as usize;
        let esc = escaping_set(args);
        let mut ops = Vec::new();
        for &(ov, def_bb) in &owned_vals {
            let alive_in_bb = bb == def_bb || live_in[b].contains(&ov);
            let live_at_target = target.is_some_and(|t| live_in[t.0 as usize].contains(&ov));
            if dom.dominates(def_bb, bb) && alive_in_bb && !live_at_target && !esc.contains(&ov) {
                ops.push(RelOp::Arc(ov));
            }
        }
        for &(sv, def_bb) in &owned_strs {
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
                    if borrowed_params.contains(&rv) {
                        func.push_inst(bb, None, InstOp::Retain(rv));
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
                let mut split_edge =
                    |rels: Vec<RelOp>, target: &mut BlockId, args: &mut Vec<ValId>| -> bool {
                        if rels.is_empty() {
                            return false;
                        }
                        let edge = func.new_block();
                        for op in rels {
                            func.push_inst(edge, None, op.into_inst());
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
                    };
                let updated = split_edge(then_only, &mut then_bb, &mut then_args)
                    | split_edge(else_only, &mut else_bb, &mut else_args);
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
            Terminator::Unreachable => {}
        }
    }
    if split_any {
        func.recompute_preds();
    }
}

// ---------------------------------------------------------------------------
// Utility: rewrite all ValId uses
// ---------------------------------------------------------------------------

fn rewrite_all_uses(func: &mut IrFunc, map: &HashMap<ValId, ValId>) {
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
    use crate::ir::CmpOp;
    use crate::types::{ModuleId, TypeDefId};

    #[test]
    fn sroa_eliminates_struct_init_and_field_get() {
        let mut f = IrFunc::new(FnId(0), "sroa_test".into(), IrType::I64);
        let bb = f.new_block();
        let x = f.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(3)).1.unwrap();
        let y = f.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(4)).1.unwrap();
        let def = TypeDefId {
            module: ModuleId(0),
            index: 0,
        };
        let s = f
            .push_inst(
                bb,
                Some(IrType::Struct {
                    def,
                    slots: 2,
                }),
                InstOp::StructInit {
                    def,
                    fields: vec![x, y],
                },
            )
            .1
            .unwrap();
        let fx = f
            .push_inst(
                bb,
                Some(IrType::I64),
                InstOp::FieldGet {
                    base: s,
                    slot_off: 0,
                },
            )
            .1
            .unwrap();
        let fy = f
            .push_inst(
                bb,
                Some(IrType::I64),
                InstOp::FieldGet {
                    base: s,
                    slot_off: 1,
                },
            )
            .1
            .unwrap();
        let sum = f
            .push_inst(
                bb,
                Some(IrType::I64),
                InstOp::BinOp {
                    op: BinOp::Add,
                    lhs: fx,
                    rhs: fy,
                    is_float: false,
                    is_unsigned: false,
                },
            )
            .1
            .unwrap();
        f.set_term(
            bb,
            Terminator::Return {
                vals: vec![sum],
            },
        );

        pass_sroa(&mut f);
        assert!(
            !f.insts
                .iter()
                .any(|i| matches!(i.op, InstOp::StructInit { .. } | InstOp::FieldGet { .. })),
            "SROA should eliminate StructInit and FieldGet"
        );
        let add_inst = f.insts[sum.0 as usize].op.clone();
        assert!(
            matches!(add_inst, InstOp::BinOp { op: BinOp::Add, lhs, rhs, .. } if lhs == x && rhs == y),
            "SROA should forward scalar fields x and y directly into Add, got {add_inst:?}"
        );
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

        optimize(&mut f);

        // Preheader must contain ArrHdr strictly before the hoisted BoundsCheck.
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
        // Loop body must have 0 BoundsCheck and 0 Retain/Release, using ArrGet1Raw/ArrSet1Raw.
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

        optimize(&mut f);
        assert!(
            !f.blocks[pre.0 as usize]
                .insts
                .iter()
                .any(|&id| matches!(f.insts[id.0 as usize].op, InstOp::ArrHdr { .. })),
            "P0-1: ArrHdr must NOT be hoisted when any ArrayPush occurs in the loop"
        );
    }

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
        // Only then_bb allocates `inner` and stores it into `outer`.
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

        optimize(&mut f);
        // then_bb must Retain(inner) strictly before ArrayPush AND Release(inner) strictly after ArrayPush.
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
        // else_bb must NOT Release(inner) because then_bb does not dominate else_bb!
        assert!(
            !f.blocks[else_bb.0 as usize]
                .insts
                .iter()
                .any(|&id| matches!(f.insts[id.0 as usize].op, InstOp::Release(_)))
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

        optimize(&mut f);
        // Must NOT hoist BoundsCheck(1023, len) into preheader because n could be 0!
        assert!(
            !f.blocks[pre.0 as usize]
                .insts
                .iter()
                .any(|&id| matches!(f.insts[id.0 as usize].op, InstOp::BoundsCheck { .. }))
        );
    }
}
