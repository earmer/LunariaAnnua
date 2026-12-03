//! Optimization pass pipeline over the flat SSA IR:
//! 1. **SROA + Copy Forwarding** ([`pass_sroa`])
//! 2. **Array Header LICM** ([`pass_array_licm`])
//! 3. **Redundant Bounds-Check Hoisting & Elimination** ([`pass_bce`])
//! 4. **Pre-Regalloc Compare-Branch Fusion** ([`pass_fuse_branch_cmp`])
//! 5. **Compile-Time ARC Elision (Borrow-by-Default)** ([`pass_arc_elision`])
//!
//! Fusion must precede ARC elision: `BranchCmp` reads its operands at the
//! terminator, so ARC liveness has to see those reads when it places releases.

mod arc;
mod bce;
mod cfg;
mod fuse;
mod licm;
pub mod sem_arc;
pub mod sem_cfg;
pub mod sem_sroa;
mod sroa;

pub use arc::pass_arc_elision;
pub use bce::pass_bce;
pub use fuse::pass_fuse_branch_cmp;
pub use licm::pass_array_licm;
pub use sem_arc::pass_sem_arc;
pub use sem_sroa::pass_sem_sroa;
pub use sroa::pass_sroa;

use super::IrFunc;

/// Runs all optimization passes in order on `func`.
pub fn optimize(func: &mut IrFunc) {
    optimize_with_flags(func, true);
}

/// Runs the IR pipeline on `func`.
///
/// `recompute_preds` and `pass_arc_elision` are mandatory and always run: ARC
/// elision establishes the borrow-by-default ownership ABI that emission relies on.
/// SROA, array-header LICM, BCE, and BranchCmp fusion are optional and skipped
/// when `optimize == false` (used by differential probes and debugging).
pub fn optimize_with_flags(func: &mut IrFunc, optimize: bool) {
    func.recompute_preds();
    if optimize {
        pass_sroa(func);
        pass_array_licm(func);
        pass_bce(func);
        // Fusion must precede ARC elision: `BranchCmp` reads its operands at the
        // terminator, so ARC liveness has to see those reads when placing releases.
        pass_fuse_branch_cmp(func);
    }
    pass_arc_elision(func);
}
