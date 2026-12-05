//! Linear-scan register allocator over flat SSA IR (`0..255` VM registers).

use super::{BlockId, InstOp, IrFunc, Terminator, ValId};

/// Result of register allocation for an `IrFunc`.
#[derive(Clone, Debug)]
pub struct RegAllocResult {
    /// Assigned base VM register for each `ValId` (indexed by `ValId.0`).
    pub val_regs: Vec<u8>,
    /// RPO block order used for liveness & emission.
    pub rpo: Vec<BlockId>,
    /// Peak register count (`FunctionMeta::max_stack_size`).
    pub max_stack_size: u8,
}

/// Live interval `[start, end]` in linearized RPO instruction positions.
#[derive(Copy, Clone, Debug)]
struct Interval {
    val: ValId,
    start: u32,
    end: u32,
    slots: u8,
    fixed_reg: Option<u8>,
}

/// Allocates VM registers `0..255` for all SSA values in `func`.
pub fn allocate_regs(func: &IrFunc) -> Result<RegAllocResult, String> {
    let rpo = func.rpo();
    let num_vals = func.val_types.len();
    let mut start = vec![u32::MAX; num_vals];
    let mut end = vec![0u32; num_vals];

    let record_def = |v: ValId, pos: u32, start: &mut [u32], end: &mut [u32]| {
        let i = v.0 as usize;
        if pos < start[i] {
            start[i] = pos;
        }
        if pos > end[i] {
            end[i] = pos;
        }
    };
    let record_use = |v: ValId, pos: u32, start: &mut [u32], end: &mut [u32]| {
        let i = v.0 as usize;
        if pos > end[i] {
            end[i] = pos;
        }
        if start[i] == u32::MAX {
            start[i] = pos;
        }
    };

    // Function parameters live at position 0.
    let mut fixed = vec![None; num_vals];
    let mut param_reg: u8 = 0;
    for &(v, ty, _) in &func.params {
        let slots = ty.slots();
        if slots == 0 {
            continue;
        }
        fixed[v.0 as usize] = Some(param_reg);
        param_reg = param_reg
            .checked_add(slots)
            .ok_or_else(|| "function parameters exceed 255 registers".to_string())?;
        record_def(v, 0, &mut start, &mut end);
    }

    // Assign linear positions to each block/instruction in RPO.
    let mut block_start_pos = vec![0u32; func.blocks.len()];
    let mut block_end_pos = vec![0u32; func.blocks.len()];
    let mut pos: u32 = 1;

    for &bb in &rpo {
        block_start_pos[bb.0 as usize] = pos;
        let block = &func.blocks[bb.0 as usize];
        for &p in &block.params {
            record_def(p, pos, &mut start, &mut end);
        }
        pos += 1;

        for &iid in &block.insts {
            let inst = &func.insts[iid.0 as usize];
            if matches!(inst.op, InstOp::Nop) {
                continue;
            }
            for_each_use(&inst.op, |u| record_use(u, pos, &mut start, &mut end));
            if let Some(res) = inst.result {
                record_def(res, pos, &mut start, &mut end);
            }
            match &inst.op {
                InstOp::LoadStr {
                    len_val,
                    ..
                }
                | InstOp::StrConcat {
                    hi_val: len_val,
                    ..
                }
                | InstOp::StrSlice {
                    hi_val: len_val,
                    ..
                } => record_def(*len_val, pos, &mut start, &mut end),
                InstOp::ArraySlice {
                    out_meta,
                    ..
                } => record_def(*out_meta, pos, &mut start, &mut end),
                InstOp::ArrayLoad {
                    extra_dsts,
                    ..
                } => {
                    for &d in extra_dsts {
                        record_def(d, pos, &mut start, &mut end);
                    }
                }
                InstOp::Call {
                    extra_rets,
                    ..
                } => {
                    for &d in extra_rets {
                        record_def(d, pos, &mut start, &mut end);
                    }
                }
                InstOp::CallHost {
                    extra_ret: Some(d),
                    ..
                } => {
                    record_def(*d, pos, &mut start, &mut end);
                }
                _ => {}
            }
            pos += 1;
        }

        match &block.term {
            Terminator::Jump {
                args,
                ..
            } => {
                for &a in args {
                    record_use(a, pos, &mut start, &mut end);
                }
            }
            Terminator::Branch {
                cond,
                then_args,
                else_args,
                ..
            } => {
                record_use(*cond, pos, &mut start, &mut end);
                for &a in then_args.iter().chain(else_args.iter()) {
                    record_use(a, pos, &mut start, &mut end);
                }
            }
            Terminator::Return {
                vals,
            } => {
                for &v in vals {
                    record_use(v, pos, &mut start, &mut end);
                }
            }
            Terminator::Unreachable => {}
        }
        block_end_pos[bb.0 as usize] = pos;
        pos += 1;
    }

    // Extend live intervals across loop back-edges: if a value is live at a loop header
    // (start <= header_start && end >= header_start), extend end to max(end, backedge_end).
    for &bb in &rpo {
        let b_end = block_end_pos[bb.0 as usize];
        let mut check_backedge = |target: BlockId| {
            let t_start = block_start_pos[target.0 as usize];
            if t_start <= b_end {
                for i in 0..num_vals {
                    if start[i] <= t_start && end[i] >= t_start && end[i] < b_end {
                        end[i] = b_end;
                    }
                }
            }
        };
        match &func.blocks[bb.0 as usize].term {
            Terminator::Jump {
                target,
                ..
            } => check_backedge(*target),
            Terminator::Branch {
                then_bb,
                else_bb,
                ..
            } => {
                check_backedge(*then_bb);
                check_backedge(*else_bb);
            }
            Terminator::Return {
                ..
            }
            | Terminator::Unreachable => {}
        }
    }

    // Build sorted intervals.
    let mut intervals = Vec::with_capacity(num_vals);
    for i in 0..num_vals {
        let slots = func.val_types[i].slots();
        if slots > 0 && start[i] != u32::MAX {
            intervals.push(Interval {
                val: ValId(i as u32),
                start: start[i],
                end: end[i],
                slots,
                fixed_reg: fixed[i],
            });
        }
    }
    intervals.sort_by_key(|iv| (iv.start, iv.val.0));

    // Deterministic linear-scan register allocation.
    let mut val_regs = vec![0u8; num_vals];
    let mut active: Vec<(u32 /* end */, u8 /* reg */, u8 /* slots */)> = Vec::new();
    let mut in_use = [false; 256];
    let mut max_reg: u8 = param_reg;

    for iv in intervals {
        // Expire finished intervals.
        active.retain(|&(a_end, a_reg, a_slots)| {
            if a_end < iv.start {
                for s in 0..a_slots {
                    in_use[(a_reg + s) as usize] = false;
                }
                false
            } else {
                true
            }
        });

        let reg = if let Some(r) = iv.fixed_reg {
            r
        } else {
            find_free_range(&in_use, iv.slots)
                .ok_or_else(|| "register overflow: function exceeds 255 registers".to_string())?
        };

        for s in 0..iv.slots {
            in_use[(reg + s) as usize] = true;
        }
        val_regs[iv.val.0 as usize] = reg;
        let top = reg
            .checked_add(iv.slots)
            .ok_or_else(|| "register overflow: function exceeds 255 registers".to_string())?;
        if top > max_reg {
            max_reg = top;
        }
        active.push((iv.end, reg, iv.slots));
    }

    Ok(RegAllocResult {
        val_regs,
        rpo,
        max_stack_size: max_reg.max(1),
    })
}

fn find_free_range(in_use: &[bool; 256], slots: u8) -> Option<u8> {
    let slots = slots as usize;
    let mut r = 0usize;
    while r + slots <= 255 {
        if (0..slots).all(|s| !in_use[r + s]) {
            return Some(r as u8);
        }
        r += 1;
    }
    None
}

/// Visits every `ValId` read by `op`.
pub fn for_each_use(op: &InstOp, f: impl FnMut(ValId)) {
    op.for_each_use(f);
}
