//! Pass 1: Scalar Replacement of Aggregates (SROA) & Copy Forwarding.

use std::collections::HashMap;

use super::cfg::{resolve_val, rewrite_all_uses};
use crate::ir::{InstOp, IrFunc, Terminator, ValId, regalloc};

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
            regalloc::for_each_use(&func.insts[iid.0 as usize].op, |u| {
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
            Terminator::BranchCmp {
                lhs,
                rhs,
                then_args,
                else_args,
                ..
            } => {
                used[lhs.0 as usize] = true;
                used[rhs.0 as usize] = true;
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

#[cfg(test)]
mod tests {
    use lunaria_syntax::BinOp;

    use super::*;
    use crate::checker::FnId;
    use crate::ir::IrType;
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
    fn sroa_forwards_field_set_and_copy_to_return() {
        let mut f = IrFunc::new(FnId(0), "sroa_set".into(), IrType::I64);
        let bb = f.new_block();
        let x = f.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(1)).1.unwrap();
        let y = f.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(2)).1.unwrap();
        let z = f.push_inst(bb, Some(IrType::I64), InstOp::ConstI64(9)).1.unwrap();
        let def = TypeDefId {
            module: ModuleId(0),
            index: 0,
        };
        let s_ty = IrType::Struct {
            def,
            slots: 2,
        };
        let s0 = f
            .push_inst(
                bb,
                Some(s_ty),
                InstOp::StructInit {
                    def,
                    fields: vec![x, y],
                },
            )
            .1
            .unwrap();
        let s1 = f
            .push_inst(
                bb,
                Some(s_ty),
                InstOp::FieldSet {
                    base: s0,
                    slot_off: 1,
                    val: z,
                },
            )
            .1
            .unwrap();
        let s2 = f.push_inst(bb, Some(s_ty), InstOp::Copy(s1)).1.unwrap();
        let got = f
            .push_inst(
                bb,
                Some(IrType::I64),
                InstOp::FieldGet {
                    base: s2,
                    slot_off: 1,
                },
            )
            .1
            .unwrap();
        f.set_term(
            bb,
            Terminator::Return {
                vals: vec![got],
            },
        );

        pass_sroa(&mut f);
        assert!(
            matches!(f.blocks[bb.0 as usize].term, Terminator::Return { ref vals } if vals == &[z])
        );
        assert!(!f.insts.iter().any(|i| matches!(
            i.op,
            InstOp::FieldGet { .. } | InstOp::FieldSet { .. } | InstOp::Copy(_)
        )));
    }
}
