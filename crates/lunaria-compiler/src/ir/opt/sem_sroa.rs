//! Semantic SROA & Copy Forwarding over [`SemFunc`].

use std::collections::HashMap;

use super::sem_cfg::{resolve_val, rewrite_all_uses};
use crate::ir::ValId;
use crate::ir::sem::{SemFunc, SemOp};

#[derive(Clone)]
enum StructOrigin {
    Make(Vec<ValId>),
    Set {
        base: ValId,
        field_idx: usize,
        val: ValId,
    },
}

fn resolve_forwarded(forwarded: &HashMap<ValId, ValId>, mut v: ValId) -> ValId {
    for _ in 0..=forwarded.len() {
        let Some(&next) = forwarded.get(&v) else {
            break;
        };
        if next == v {
            break;
        }
        v = next;
    }
    v
}

fn lookup_field(
    origins: &HashMap<ValId, StructOrigin>,
    forwarded: &HashMap<ValId, ValId>,
    mut base: ValId,
    field_idx: usize,
) -> Option<ValId> {
    for _ in 0..=origins.len() {
        base = resolve_forwarded(forwarded, base);
        match origins.get(&base)? {
            StructOrigin::Make(fields) => {
                return fields.get(field_idx).map(|&v| resolve_forwarded(forwarded, v));
            }
            StructOrigin::Set {
                base: prev,
                field_idx: set_idx,
                val,
            } => {
                if *set_idx == field_idx {
                    return Some(resolve_forwarded(forwarded, *val));
                }
                base = *prev;
            }
        }
    }
    None
}

/// Forwards `FieldGet` through `StructMake`/`FieldSet` chains, forwards `Copy`
/// chains, and eliminates dead aggregate/copy instructions.
pub fn pass_sem_sroa(func: &mut SemFunc) {
    let mut origins: HashMap<ValId, StructOrigin> = HashMap::new();
    let mut forwarded: HashMap<ValId, ValId> = HashMap::new();

    let rpo = func.rpo();
    for bb in rpo {
        let insts = func.blocks[bb.0 as usize].insts.clone();
        for iid in insts {
            let inst = func.insts[iid.0 as usize].clone();
            match inst.op {
                SemOp::StructMake {
                    fields,
                    ..
                } => {
                    if let Some(res) = inst.result {
                        let resolved = fields
                            .into_iter()
                            .map(|v| resolve_forwarded(&forwarded, v))
                            .collect();
                        origins.insert(res, StructOrigin::Make(resolved));
                    }
                }
                SemOp::FieldSet {
                    base,
                    field_idx,
                    val,
                } => {
                    if let Some(res) = inst.result {
                        origins.insert(
                            res,
                            StructOrigin::Set {
                                base: resolve_forwarded(&forwarded, base),
                                field_idx,
                                val: resolve_forwarded(&forwarded, val),
                            },
                        );
                    }
                }
                SemOp::FieldGet {
                    base,
                    field_idx,
                } => {
                    if let Some(res) = inst.result
                        && let Some(target) = lookup_field(&origins, &forwarded, base, field_idx)
                    {
                        forwarded.insert(res, target);
                        rewrite_all_uses(func, res, target);
                        func.insts[iid.0 as usize].op = SemOp::Nop;
                    }
                }
                SemOp::Copy(src) => {
                    let target = resolve_forwarded(&forwarded, resolve_val(func, src));
                    if let Some(res) = inst.result {
                        forwarded.insert(res, target);
                        rewrite_all_uses(func, res, target);
                        func.insts[iid.0 as usize].op = SemOp::Nop;
                    }
                }
                _ => {}
            }
        }
    }

    // Dead-op DCE: iterate to fixed point so eliminating FieldSet also frees its base StructMake.
    loop {
        let mut use_counts = vec![0u32; func.val_types.len()];
        for b in &func.blocks {
            for &iid in &b.insts {
                let inst = &func.insts[iid.0 as usize];
                if !matches!(inst.op, SemOp::Nop) {
                    inst.op.for_each_use(|v| use_counts[v.0 as usize] += 1);
                }
            }
            b.term.for_each_use(|v| use_counts[v.0 as usize] += 1);
        }

        let mut changed = false;
        for inst in &mut func.insts {
            if matches!(
                inst.op,
                SemOp::FieldGet { .. }
                    | SemOp::Copy(_)
                    | SemOp::StructMake { .. }
                    | SemOp::FieldSet { .. }
            ) && inst.result.is_some_and(|r| use_counts[r.0 as usize] == 0)
            {
                inst.op = SemOp::Nop;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use lunaria_syntax::BinOp;

    use super::*;
    use crate::checker::FnId;
    use crate::ir::sem::{SemStructDef, SemStructTable, SemTerminator, SemType};
    use crate::ir::verify::verify_ir;
    use crate::types::{ModuleId, StructKind, TypeDefId};

    fn point_struct() -> (TypeDefId, SemStructTable) {
        let def = TypeDefId {
            module: ModuleId(0),
            index: 0,
        };
        let mut structs = SemStructTable::new();
        structs.insert(
            def,
            SemStructDef {
                fields: vec![SemType::I64, SemType::I64],
                kind: StructKind::Value,
            },
        );
        (def, structs)
    }

    #[test]
    fn sem_sroa_eliminates_struct_make_and_field_get() {
        let (def, structs) = point_struct();
        let mut f = SemFunc::new(FnId(0), "sem_sroa_make".into(), SemType::I64);
        let bb = f.new_block();
        let x = f.push_inst(bb, Some(SemType::I64), SemOp::ConstI64(3)).1.unwrap();
        let y = f.push_inst(bb, Some(SemType::I64), SemOp::ConstI64(4)).1.unwrap();
        let s = f
            .push_inst(
                bb,
                Some(SemType::Struct(def)),
                SemOp::StructMake {
                    def,
                    fields: vec![x, y],
                },
            )
            .1
            .unwrap();
        let fx = f
            .push_inst(
                bb,
                Some(SemType::I64),
                SemOp::FieldGet {
                    base: s,
                    field_idx: 0,
                },
            )
            .1
            .unwrap();
        let fy = f
            .push_inst(
                bb,
                Some(SemType::I64),
                SemOp::FieldGet {
                    base: s,
                    field_idx: 1,
                },
            )
            .1
            .unwrap();
        let (sum_iid, sum) = f.push_inst(
            bb,
            Some(SemType::I64),
            SemOp::BinOp {
                op: BinOp::Add,
                lhs: fx,
                rhs: fy,
            },
        );
        f.set_term(
            bb,
            SemTerminator::Return {
                val: sum,
            },
        );

        pass_sem_sroa(&mut f);
        verify_ir(&f, &structs).unwrap();
        assert!(
            !f.insts
                .iter()
                .any(|i| matches!(i.op, SemOp::StructMake { .. } | SemOp::FieldGet { .. })),
            "sem_sroa should eliminate StructMake and FieldGet"
        );
        assert!(matches!(
            f.insts[sum_iid.0 as usize].op,
            SemOp::BinOp {
                op: BinOp::Add,
                lhs,
                rhs,
            } if lhs == x && rhs == y
        ));
    }

    #[test]
    fn sem_sroa_forwards_field_set_chain_and_copy() {
        let (def, structs) = point_struct();
        let mut f = SemFunc::new(FnId(0), "sem_sroa_set".into(), SemType::I64);
        let bb = f.new_block();
        let x = f.push_inst(bb, Some(SemType::I64), SemOp::ConstI64(1)).1.unwrap();
        let y = f.push_inst(bb, Some(SemType::I64), SemOp::ConstI64(2)).1.unwrap();
        let z = f.push_inst(bb, Some(SemType::I64), SemOp::ConstI64(9)).1.unwrap();

        let s0 = f
            .push_inst(
                bb,
                Some(SemType::Struct(def)),
                SemOp::StructMake {
                    def,
                    fields: vec![x, y],
                },
            )
            .1
            .unwrap();
        let s1 = f
            .push_inst(
                bb,
                Some(SemType::Struct(def)),
                SemOp::FieldSet {
                    base: s0,
                    field_idx: 1,
                    val: z,
                },
            )
            .1
            .unwrap();
        let s2 = f.push_inst(bb, Some(SemType::Struct(def)), SemOp::Copy(s1)).1.unwrap();
        let got0 = f
            .push_inst(
                bb,
                Some(SemType::I64),
                SemOp::FieldGet {
                    base: s2,
                    field_idx: 0,
                },
            )
            .1
            .unwrap();
        let got1 = f
            .push_inst(
                bb,
                Some(SemType::I64),
                SemOp::FieldGet {
                    base: s2,
                    field_idx: 1,
                },
            )
            .1
            .unwrap();
        let (sum_iid, sum) = f.push_inst(
            bb,
            Some(SemType::I64),
            SemOp::BinOp {
                op: BinOp::Add,
                lhs: got0,
                rhs: got1,
            },
        );
        f.set_term(
            bb,
            SemTerminator::Return {
                val: sum,
            },
        );

        pass_sem_sroa(&mut f);
        verify_ir(&f, &structs).unwrap();
        assert!(matches!(
            f.insts[sum_iid.0 as usize].op,
            SemOp::BinOp {
                op: BinOp::Add,
                lhs,
                rhs,
            } if lhs == x && rhs == z
        ));
        assert!(!f.insts.iter().any(|i| matches!(
            i.op,
            SemOp::FieldGet { .. }
                | SemOp::FieldSet { .. }
                | SemOp::StructMake { .. }
                | SemOp::Copy(_)
        )));
    }
}
