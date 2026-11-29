//! Pre-regalloc compare-branch fusion and dead compare elimination.
//!
//! Rewrites `Terminator::Branch { cond, .. }` into `Terminator::BranchCmp { op, lhs, rhs, .. }`
//! whenever `cond` is defined by a fusible `InstOp::Cmp`, without manually deleting the `Cmp`.
//! Standard use-count DCE then replaces any `Cmp` whose result has zero remaining uses with `Nop`.

use crate::ir::{CmpOp, DEF_PARAM, InstOp, IrFunc, Terminator};

fn is_fusible_cmp(op: CmpOp) -> bool {
    matches!(op, CmpOp::Eq | CmpOp::Ne | CmpOp::LtI64 | CmpOp::LeI64 | CmpOp::GtI64 | CmpOp::GeI64)
}

/// Fuses `Cmp` + `Branch` into `Terminator::BranchCmp` and eliminates now-dead `Cmp` instructions.
pub fn pass_fuse_branch_cmp(func: &mut IrFunc) {
    let mut fused_any = false;
    for b in 0..func.blocks.len() {
        let Terminator::Branch {
            cond,
            ..
        } = func.blocks[b].term
        else {
            continue;
        };
        let def = func.val_defs[cond.0 as usize];
        if def == DEF_PARAM {
            continue;
        }
        let InstOp::Cmp {
            op,
            lhs,
            rhs,
        } = func.insts[def.0 as usize].op
        else {
            continue;
        };
        if !is_fusible_cmp(op) {
            continue;
        }
        let old = std::mem::replace(&mut func.blocks[b].term, Terminator::Unreachable);
        if let Terminator::Branch {
            then_bb,
            then_args,
            else_bb,
            else_args,
            ..
        } = old
        {
            func.blocks[b].term = Terminator::BranchCmp {
                op,
                lhs,
                rhs,
                then_bb,
                then_args,
                else_bb,
                else_args,
            };
            fused_any = true;
        }
    }

    if !fused_any {
        return;
    }

    // Standard DCE on pure `Cmp` instructions: remove iff `result` has 0 remaining uses.
    let mut use_counts = vec![0u32; func.val_types.len()];
    for bb in &func.blocks {
        for &iid in &bb.insts {
            let inst = &func.insts[iid.0 as usize];
            if !matches!(inst.op, InstOp::Nop) {
                inst.op.for_each_use(|v| use_counts[v.0 as usize] += 1);
            }
        }
        bb.term.for_each_use(|v| use_counts[v.0 as usize] += 1);
    }

    for inst in &mut func.insts {
        if matches!(inst.op, InstOp::Cmp { .. })
            && inst.result.is_some_and(|r| use_counts[r.0 as usize] == 0)
        {
            inst.op = InstOp::Nop;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checker::FnId;
    use crate::ir::IrType;

    #[test]
    fn single_use_cmp_fuses_and_is_dced() {
        let mut f = IrFunc::new(FnId(0), "single_use".into(), IrType::I64);
        let a = f.new_val(IrType::I64, DEF_PARAM);
        let b = f.new_val(IrType::I64, DEF_PARAM);
        f.params.push((a, IrType::I64, false));
        f.params.push((b, IrType::I64, false));

        let entry = f.new_block();
        let then_bb = f.new_block();
        let else_bb = f.new_block();
        let (cmp_iid, cmp_val) = f.push_inst(
            entry,
            Some(IrType::Bool),
            InstOp::Cmp {
                op: CmpOp::LtI64,
                lhs: a,
                rhs: b,
            },
        );
        f.set_term(
            entry,
            Terminator::Branch {
                cond: cmp_val.unwrap(),
                then_bb,
                then_args: vec![],
                else_bb,
                else_args: vec![],
            },
        );
        let one = f.push_inst(then_bb, Some(IrType::I64), InstOp::ConstI64(1)).1.unwrap();
        f.set_term(
            then_bb,
            Terminator::Return {
                vals: vec![one],
            },
        );
        let zero = f.push_inst(else_bb, Some(IrType::I64), InstOp::ConstI64(0)).1.unwrap();
        f.set_term(
            else_bb,
            Terminator::Return {
                vals: vec![zero],
            },
        );

        pass_fuse_branch_cmp(&mut f);

        assert!(matches!(
            f.blocks[entry.0 as usize].term,
            Terminator::BranchCmp {
                op: CmpOp::LtI64,
                lhs,
                rhs,
                ..
            } if lhs == a && rhs == b
        ));
        assert!(matches!(f.insts[cmp_iid.0 as usize].op, InstOp::Nop));
    }

    #[test]
    fn multi_use_cmp_survives_dce() {
        let mut f = IrFunc::new(FnId(0), "multi_use".into(), IrType::Bool);
        let a = f.new_val(IrType::I64, DEF_PARAM);
        let b = f.new_val(IrType::I64, DEF_PARAM);
        f.params.push((a, IrType::I64, false));
        f.params.push((b, IrType::I64, false));

        let entry = f.new_block();
        let then_bb = f.new_block();
        let else_bb = f.new_block();
        let (cmp_iid, cmp_val) = f.push_inst(
            entry,
            Some(IrType::Bool),
            InstOp::Cmp {
                op: CmpOp::LtI64,
                lhs: a,
                rhs: b,
            },
        );
        let c = cmp_val.unwrap();
        f.set_term(
            entry,
            Terminator::Branch {
                cond: c,
                then_bb,
                then_args: vec![],
                else_bb,
                else_args: vec![],
            },
        );
        f.set_term(
            then_bb,
            Terminator::Return {
                vals: vec![c],
            },
        );
        let fls = f.push_inst(else_bb, Some(IrType::Bool), InstOp::ConstBool(false)).1.unwrap();
        f.set_term(
            else_bb,
            Terminator::Return {
                vals: vec![fls],
            },
        );

        pass_fuse_branch_cmp(&mut f);

        assert!(matches!(
            f.blocks[entry.0 as usize].term,
            Terminator::BranchCmp {
                op: CmpOp::LtI64,
                lhs,
                rhs,
                ..
            } if lhs == a && rhs == b
        ));
        assert!(matches!(f.insts[cmp_iid.0 as usize].op, InstOp::Cmp { .. }));
    }
}
