//! Optimization pass pipeline over Semantic IR (`SemFunc`) and flat SSA IR (`IrFunc`):
//!
//! Semantic IR passes:
//! 1. **Semantic SROA + Copy Forwarding** ([`pass_sem_sroa`])
//! 2. **Semantic Compile-Time ARC Elision (Borrow-by-Default)** ([`pass_sem_arc`])
//!
//! Flat SSA IR passes (post slot-expansion):
//! 3. **Array Header LICM** ([`pass_array_licm`])
//! 4. **Redundant Bounds-Check Hoisting & Elimination** ([`pass_bce`])
//! 5. **Pre-Regalloc Compare-Branch Fusion** ([`pass_fuse_branch_cmp`])

mod bce;
mod cfg;
mod fuse;
mod licm;
pub mod sem_arc;
pub mod sem_cfg;
pub mod sem_sroa;

pub use bce::pass_bce;
pub use fuse::pass_fuse_branch_cmp;
pub use licm::pass_array_licm;
pub use sem_arc::pass_sem_arc;
pub use sem_sroa::pass_sem_sroa;

use super::IrFunc;

/// Runs the post-expansion flat IR optimization pipeline on `func`.
pub fn optimize_flat_with_flags(func: &mut IrFunc, optimize: bool) {
    func.recompute_preds();
    if optimize {
        pass_array_licm(func);
        pass_bce(func);
        pass_fuse_branch_cmp(func);
    }
}
