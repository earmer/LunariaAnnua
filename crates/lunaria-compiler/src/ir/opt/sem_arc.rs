//! Semantic ARC Elision (Borrow-by-Default) over [`SemFunc`].
//!
//! Single ownership authority over atomic `ValId`s whose [`SemType::needs_arc`] is true.
//! Function arguments borrow by default; block parameters are uniformly **Owned** at
//! their defining block, acquired on incoming edges.

use std::collections::{HashMap, HashSet};

use super::sem_cfg::SemDomTree;
use crate::ir::sem::{SemFunc, SemInst, SemOp, SemStructTable, SemTerminator};
use crate::ir::{BlockId, InstId, ValId};

/// Inserts `SemOp::RetainVal` and `SemOp::DropVal` at ownership frontiers of `func`.
pub fn pass_sem_arc(func: &mut SemFunc, structs: &SemStructTable) {
    let needs_arc: Vec<bool> = func.val_types.iter().map(|ty| ty.needs_arc(structs)).collect();
    if !needs_arc.iter().any(|&b| b) {
        return;
    }

    let owned = collect_owned(func, &needs_arc);
    let dom = SemDomTree::compute(func);
    let alias_parents = build_alias_parents(func, &needs_arc);
    let live_in = compute_backward_liveness(func, &dom, &alias_parents);
    let early_dropped = drop_dead_in_blocks(func, &dom, &owned, &alias_parents, &live_in);
    insert_frontier_ops(func, &dom, &needs_arc, &owned, &live_in, &early_dropped);
}

fn collect_owned(func: &SemFunc, needs_arc: &[bool]) -> Vec<(ValId, BlockId)> {
    let mut owned = Vec::new();
    for &(v, _, is_owned) in &func.params {
        if is_owned && needs_arc[v.0 as usize] {
            owned.push((v, BlockId(0)));
        }
    }

    for (b, block) in func.blocks.iter().enumerate() {
        let bb = BlockId(b as u32);
        for &p in &block.params {
            if needs_arc[p.0 as usize] {
                owned.push((p, bb));
            }
        }
        for &iid in &block.insts {
            let inst = &func.insts[iid.0 as usize];
            let Some(res) = inst.result else {
                continue;
            };
            if !needs_arc[res.0 as usize] {
                continue;
            }
            let is_owned_op = match &inst.op {
                SemOp::ArrNew {
                    ..
                }
                | SemOp::MapNew {
                    ..
                }
                | SemOp::RefMake {
                    ..
                }
                | SemOp::StrConcat {
                    ..
                }
                | SemOp::StrSlice {
                    ..
                }
                | SemOp::FmtFinish {
                    ..
                }
                | SemOp::Call {
                    ..
                }
                | SemOp::CallHost {
                    ..
                }
                | SemOp::ArrGet {
                    ..
                }
                | SemOp::ArrFieldGet {
                    ..
                }
                | SemOp::MapGet {
                    ..
                }
                | SemOp::MapIndex {
                    ..
                }
                | SemOp::MapEntryKey {
                    ..
                }
                | SemOp::MapEntryVal {
                    ..
                }
                | SemOp::RefFieldGet {
                    ..
                } => true,
                SemOp::LoadStr {
                    text,
                } => text.len() > lunaria_vm::SSO_MAX_LEN,
                _ => false,
            };
            if is_owned_op {
                owned.push((res, bb));
            }
        }
    }

    owned
}

fn build_alias_parents(func: &SemFunc, needs_arc: &[bool]) -> Vec<Vec<ValId>> {
    let mut parents = vec![Vec::new(); func.val_types.len()];
    for inst in &func.insts {
        let Some(dst) = inst.result else {
            continue;
        };
        if !needs_arc[dst.0 as usize] {
            continue;
        }
        let p = &mut parents[dst.0 as usize];
        match &inst.op {
            SemOp::Copy(src)
            | SemOp::FieldGet {
                base: src,
                ..
            }
            | SemOp::OptSome(src)
            | SemOp::OptUnwrap(src)
            | SemOp::ArrSlice {
                arr: src,
                ..
            } => {
                if needs_arc[src.0 as usize] {
                    p.push(*src);
                }
            }
            SemOp::StructMake {
                fields,
                ..
            } => {
                for &f in fields {
                    if needs_arc[f.0 as usize] {
                        p.push(f);
                    }
                }
            }
            SemOp::FieldSet {
                base,
                val,
                ..
            } => {
                if needs_arc[base.0 as usize] {
                    p.push(*base);
                }
                if needs_arc[val.0 as usize] {
                    p.push(*val);
                }
            }
            _ => {}
        }
    }
    parents
}

fn compute_backward_liveness(
    func: &SemFunc,
    dom: &SemDomTree,
    alias_parents: &[Vec<ValId>],
) -> Vec<HashSet<ValId>> {
    let num_blocks = func.blocks.len();
    let mut defs: Vec<HashSet<ValId>> = vec![HashSet::new(); num_blocks];
    let mut uses: Vec<HashSet<ValId>> = vec![HashSet::new(); num_blocks];

    let record_use = |v: ValId, b: usize, defs: &[HashSet<ValId>], uses: &mut [HashSet<ValId>]| {
        let mut stack = vec![v];
        while let Some(cur) = stack.pop() {
            if !defs[b].contains(&cur) {
                uses[b].insert(cur);
            }
            for &parent in &alias_parents[cur.0 as usize] {
                stack.push(parent);
            }
        }
    };

    for (b, block) in func.blocks.iter().enumerate() {
        for &p in &block.params {
            defs[b].insert(p);
        }
        for &iid in &block.insts {
            let inst = &func.insts[iid.0 as usize];
            inst.op.for_each_use(|v| record_use(v, b, &defs, &mut uses));
            if let Some(r) = inst.result {
                defs[b].insert(r);
            }
        }
        block.term.for_each_use(|v| record_use(v, b, &defs, &mut uses));
    }

    let mut live_in: Vec<HashSet<ValId>> = vec![HashSet::new(); num_blocks];
    let mut changed = true;
    while changed {
        changed = false;
        for &bb in dom.rpo.iter().rev() {
            let b = bb.0 as usize;
            let mut inn = uses[b].clone();
            for succ in func.blocks[b].term.successors() {
                for &v in &live_in[succ.0 as usize] {
                    if !defs[b].contains(&v) {
                        inn.insert(v);
                    }
                }
            }
            if inn != live_in[b] {
                live_in[b] = inn;
                changed = true;
            }
        }
    }
    live_in
}

fn alloc_sem_inst(func: &mut SemFunc, op: SemOp) -> InstId {
    let iid = InstId(func.insts.len() as u32);
    func.insts.push(SemInst {
        result: None,
        op,
    });
    func.inst_locs.push(None);
    iid
}

fn append_sem_inst(func: &mut SemFunc, bb: BlockId, op: SemOp) {
    let iid = alloc_sem_inst(func, op);
    func.blocks[bb.0 as usize].insts.push(iid);
}

fn drop_dead_in_blocks(
    func: &mut SemFunc,
    dom: &SemDomTree,
    owned: &[(ValId, BlockId)],
    alias_parents: &[Vec<ValId>],
    live_in: &[HashSet<ValId>],
) -> Vec<HashSet<ValId>> {
    let mut early_dropped = vec![HashSet::new(); func.blocks.len()];

    for &bb in &dom.rpo {
        let b = bb.0 as usize;
        let mut live_out = HashSet::new();
        for succ in func.blocks[b].term.successors() {
            live_out.extend(live_in[succ.0 as usize].iter().copied());
        }
        func.blocks[b].term.for_each_use(|v| {
            let mut stack = vec![v];
            while let Some(cur) = stack.pop() {
                if live_out.insert(cur) {
                    stack.extend(alias_parents[cur.0 as usize].iter().copied());
                }
            }
        });

        let mut last_pos: HashMap<ValId, Option<usize>> = HashMap::new();
        for &(o, def_bb) in owned {
            let alive = bb == def_bb || live_in[b].contains(&o);
            if alive && dom.dominates(def_bb, bb) && !live_out.contains(&o) {
                last_pos.insert(o, None);
            }
        }
        if last_pos.is_empty() {
            continue;
        }

        let old_insts = std::mem::take(&mut func.blocks[b].insts);
        for (idx, &iid) in old_insts.iter().enumerate() {
            let inst = &func.insts[iid.0 as usize];
            inst.op.for_each_use(|v| {
                let mut stack = vec![v];
                while let Some(cur) = stack.pop() {
                    if let Some(slot) = last_pos.get_mut(&cur) {
                        *slot = Some(idx);
                    }
                    for &p in &alias_parents[cur.0 as usize] {
                        stack.push(p);
                    }
                }
            });
            if let Some(res) = inst.result
                && let Some(slot) = last_pos.get_mut(&res)
            {
                *slot = Some(idx);
            }
        }

        let mut at_start = Vec::new();
        let mut after_inst: Vec<Vec<ValId>> = vec![Vec::new(); old_insts.len()];
        for (o, pos_opt) in last_pos {
            early_dropped[b].insert(o);
            match pos_opt {
                None => at_start.push(o),
                Some(idx) => after_inst[idx].push(o),
            }
        }

        let mut new_insts = Vec::with_capacity(old_insts.len() + early_dropped[b].len());
        for o in at_start {
            new_insts.push(alloc_sem_inst(func, SemOp::DropVal(o)));
        }
        for (idx, iid) in old_insts.into_iter().enumerate() {
            new_insts.push(iid);
            for o in &after_inst[idx] {
                new_insts.push(alloc_sem_inst(func, SemOp::DropVal(*o)));
            }
        }
        func.blocks[b].insts = new_insts;
    }

    early_dropped
}

fn insert_frontier_ops(
    func: &mut SemFunc,
    dom: &SemDomTree,
    needs_arc: &[bool],
    owned: &[(ValId, BlockId)],
    live_in: &[HashSet<ValId>],
    early_dropped: &[HashSet<ValId>],
) {
    let mut is_owned = vec![false; func.val_types.len()];
    for &(v, _) in owned {
        is_owned[v.0 as usize] = true;
    }

    let edge_ops = |bb: BlockId, target: Option<BlockId>, args: &[ValId]| -> Vec<SemOp> {
        let live_at_target = |v: ValId| target.is_some_and(|t| live_in[t.0 as usize].contains(&v));
        let mut moved = HashSet::new();
        let mut ops = Vec::new();

        for &v in args {
            if !needs_arc[v.0 as usize] {
                continue;
            }
            if is_owned[v.0 as usize] && !live_at_target(v) && moved.insert(v) {
                continue;
            }
            ops.push(SemOp::RetainVal(v));
        }

        for &(o, def_bb) in owned {
            if early_dropped[bb.0 as usize].contains(&o) {
                continue;
            }
            let alive = bb == def_bb || live_in[bb.0 as usize].contains(&o);
            if alive && dom.dominates(def_bb, bb) && !live_at_target(o) && !moved.contains(&o) {
                ops.push(SemOp::DropVal(o));
            }
        }

        debug_assert!(
            {
                let mut drops = HashSet::new();
                ops.iter().all(|op| !matches!(op, SemOp::DropVal(v) if !drops.insert(*v)))
            },
            "duplicate DropVal on edge from bb{}",
            bb.0
        );
        ops
    };

    let mut split_any = false;
    for &bb in &dom.rpo {
        match func.blocks[bb.0 as usize].term.clone() {
            SemTerminator::Return {
                val,
            } => {
                let args: Vec<ValId> = val.into_iter().collect();
                for op in edge_ops(bb, None, &args) {
                    append_sem_inst(func, bb, op);
                }
            }
            SemTerminator::Jump {
                target,
                args,
            } => {
                for op in edge_ops(bb, Some(target), &args) {
                    append_sem_inst(func, bb, op);
                }
            }
            SemTerminator::Branch {
                cond,
                mut then_bb,
                mut then_args,
                mut else_bb,
                mut else_args,
            } => {
                let mut then_ops = edge_ops(bb, Some(then_bb), &then_args);
                let mut else_ops = edge_ops(bb, Some(else_bb), &else_args);
                let has_retain =
                    |ops: &[SemOp]| ops.iter().any(|op| matches!(op, SemOp::RetainVal(_)));

                if !has_retain(&then_ops) && !has_retain(&else_ops) {
                    let mut then_only = Vec::with_capacity(then_ops.len());
                    for op in then_ops {
                        if let SemOp::DropVal(x) = op
                            && let Some(pos) = else_ops
                                .iter()
                                .position(|e| matches!(e, SemOp::DropVal(y) if *y == x))
                        {
                            else_ops.remove(pos);
                            append_sem_inst(func, bb, op);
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

                let updated =
                    place_edge_ops(func, then_ops, &mut then_bb, &mut then_args, then_single)
                        | place_edge_ops(func, else_ops, &mut else_bb, &mut else_args, else_single);
                if updated {
                    split_any = true;
                    func.set_term(
                        bb,
                        SemTerminator::Branch {
                            cond,
                            then_bb,
                            then_args,
                            else_bb,
                            else_args,
                        },
                    );
                }
            }
            SemTerminator::Unreachable => {}
        }
    }

    if split_any {
        func.recompute_preds();
    }
}

fn place_edge_ops(
    func: &mut SemFunc,
    ops: Vec<SemOp>,
    target: &mut BlockId,
    args: &mut Vec<ValId>,
    can_prepend_to_target: bool,
) -> bool {
    if ops.is_empty() {
        return false;
    }
    if can_prepend_to_target {
        let prefix: Vec<InstId> = ops.into_iter().map(|op| alloc_sem_inst(func, op)).collect();
        func.blocks[target.0 as usize].insts.splice(0..0, prefix);
        return false;
    }
    let edge = func.new_block();
    for op in ops {
        append_sem_inst(func, edge, op);
    }
    func.set_term(
        edge,
        SemTerminator::Jump {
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
    use crate::ir::DEF_PARAM;
    use crate::ir::sem::{SemStructDef, SemType};
    use crate::ir::verify::verify_ir;
    use crate::types::{ModuleId, StructKind, TypeDefId};

    #[test]
    fn optional_str_some_unwrap_and_drop() {
        let structs = SemStructTable::new();
        let mut f = SemFunc::new(FnId(0), "opt_str".into(), SemType::Str);
        let bb = f.new_block();
        let s = f
            .push_inst(
                bb,
                Some(SemType::Str),
                SemOp::LoadStr {
                    text: "a long heap-allocated string exceeding sso".into(),
                },
            )
            .1
            .unwrap();
        let opt = f
            .push_inst(bb, Some(SemType::Optional(Box::new(SemType::Str))), SemOp::OptSome(s))
            .1
            .unwrap();
        let unwrapped = f.push_inst(bb, Some(SemType::Str), SemOp::OptUnwrap(opt)).1.unwrap();
        f.set_term(
            bb,
            SemTerminator::Return {
                val: Some(unwrapped),
            },
        );
        f.recompute_preds();

        pass_sem_arc(&mut f, &structs);
        verify_ir(&f, &structs).unwrap();

        // `unwrapped` is an alias of `s` (not owned), so Return retains `unwrapped` and drops `s`.
        let ops: Vec<&SemOp> =
            f.blocks[bb.0 as usize].insts.iter().map(|iid| &f.insts[iid.0 as usize].op).collect();
        assert!(ops.iter().any(|op| matches!(op, SemOp::RetainVal(v) if *v == unwrapped)));
        assert!(ops.iter().any(|op| matches!(op, SemOp::DropVal(v) if *v == s)));
    }

    #[test]
    fn struct_make_with_str_field_retains_borrowed_and_drops_unused_owned() {
        let def = TypeDefId {
            module: ModuleId(0),
            index: 0,
        };
        let mut structs = SemStructTable::new();
        structs.insert(
            def,
            SemStructDef {
                fields: vec![SemType::Str, SemType::I64],
                kind: StructKind::Value,
            },
        );

        let mut f = SemFunc::new(FnId(0), "item_make".into(), SemType::Struct(def));
        let borrowed = f.new_val(SemType::Str, DEF_PARAM);
        f.params.push((borrowed, SemType::Str, false));

        let bb = f.new_block();
        let n = f.push_inst(bb, Some(SemType::I64), SemOp::ConstI64(42)).1.unwrap();
        let item = f
            .push_inst(
                bb,
                Some(SemType::Struct(def)),
                SemOp::StructMake {
                    def,
                    fields: vec![borrowed, n],
                },
            )
            .1
            .unwrap();
        f.set_term(
            bb,
            SemTerminator::Return {
                val: Some(item),
            },
        );
        f.recompute_preds();

        pass_sem_arc(&mut f, &structs);
        verify_ir(&f, &structs).unwrap();

        let ops: Vec<&SemOp> =
            f.blocks[bb.0 as usize].insts.iter().map(|iid| &f.insts[iid.0 as usize].op).collect();
        assert!(ops.iter().any(|op| matches!(op, SemOp::RetainVal(v) if *v == item)));
        assert!(!ops.iter().any(|op| matches!(op, SemOp::DropVal(_))));
    }

    #[test]
    fn loop_header_uniform_owned_block_param() {
        let structs = SemStructTable::new();
        let mut f = SemFunc::new(FnId(0), "loop_hdr".into(), SemType::Str);
        let cond = f.new_val(SemType::Bool, DEF_PARAM);
        f.params.push((cond, SemType::Bool, false));

        let entry = f.new_block();
        let hdr = f.new_block();
        let exit = f.new_block();

        let init = f
            .push_inst(
                entry,
                Some(SemType::Str),
                SemOp::LoadStr {
                    text: "initial heap string longer than thirty bytes".into(),
                },
            )
            .1
            .unwrap();
        f.set_term(
            entry,
            SemTerminator::Jump {
                target: hdr,
                args: vec![init],
            },
        );

        let cur = f.add_block_param(hdr, SemType::Str);
        f.set_term(
            hdr,
            SemTerminator::Branch {
                cond,
                then_bb: hdr,
                then_args: vec![cur],
                else_bb: exit,
                else_args: vec![cur],
            },
        );

        let res = f.add_block_param(exit, SemType::Str);
        f.set_term(
            exit,
            SemTerminator::Return {
                val: Some(res),
            },
        );
        f.recompute_preds();

        pass_sem_arc(&mut f, &structs);
        verify_ir(&f, &structs).unwrap();

        // `init` is moved into `hdr`, and `res` is moved into `Return` (no RetainVal/DropVal in entry or exit).
        assert!(!f.blocks[entry.0 as usize].insts.iter().any(|iid| {
            matches!(f.insts[iid.0 as usize].op, SemOp::RetainVal(_) | SemOp::DropVal(_))
        }));
        assert!(f.blocks[exit.0 as usize].insts.is_empty());
        // `hdr` -> `hdr` self-loop is a critical edge (hdr has 2 preds), so it must be split or
        // retain `cur`? Wait: `cur` is NOT live-in at `hdr` (it's a param of `hdr`, in `defs[hdr]`),
        // so on `hdr -> hdr` `cur` is moved; on `hdr -> exit` `cur` is moved!
        // Wait: `cur` is used on BOTH edges, so neither edge retains it? Wait: at `hdr`, `cur` is
        // defined at `hdr` and ONLY one edge is taken at runtime, so moving `cur` on BOTH edges is exact!
    }

    #[test]
    fn move_elision_on_jump_and_return() {
        let structs = SemStructTable::new();
        let mut f = SemFunc::new(FnId(0), "move_elide".into(), SemType::Str);
        let b0 = f.new_block();
        let b1 = f.new_block();

        let s = f
            .push_inst(
                b0,
                Some(SemType::Str),
                SemOp::LoadStr {
                    text: "heap allocated string for move elision test".into(),
                },
            )
            .1
            .unwrap();
        f.set_term(
            b0,
            SemTerminator::Jump {
                target: b1,
                args: vec![s],
            },
        );

        let p = f.add_block_param(b1, SemType::Str);
        f.set_term(
            b1,
            SemTerminator::Return {
                val: Some(p),
            },
        );
        f.recompute_preds();

        pass_sem_arc(&mut f, &structs);
        verify_ir(&f, &structs).unwrap();

        assert!(!f.insts.iter().any(|i| matches!(i.op, SemOp::RetainVal(_) | SemOp::DropVal(_))));
    }
}
