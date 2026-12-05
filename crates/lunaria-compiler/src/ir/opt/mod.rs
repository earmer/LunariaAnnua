//! Mandatory middle-end passes over Semantic IR (`SemFunc`) and flat SSA IR (`IrFunc`):
//!
//! 1. **Semantic Compile-Time ARC Elision (Borrow-by-Default)** ([`pass_sem_arc`])
//! 2. **Semantic Dominator & CFG helpers** ([`sem_cfg`])

pub mod sem_arc;
pub mod sem_cfg;

pub use sem_arc::pass_sem_arc;
pub use sem_cfg::prune_unreachable_blocks;

use super::IrFunc;

/// Runs mandatory post-expansion flat IR normalization (`recompute_preds`) on `func`.
pub fn finalize_flat_ir(func: &mut IrFunc) {
    func.recompute_preds();
}
