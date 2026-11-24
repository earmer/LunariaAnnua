//! Compile-time ARC optimization pass for Lunaria (`lunaria-arc`).
//!
//! Implements Nim `compiler/injectdestructors.nim`'s four core rules over a
//! linearized Control-Flow Graph (CFG):
//!
//! 1. **`nfFirstWrite`** ([`is_first_write`]): omits `Destroy` on guaranteed
//!    first initialization.
//! 2. **`isLastReadImpl`** ([`is_last_read`]): loop-safe CFG reachability search
//!    converting last reads into zero-cost `Sink`/`Move` + `WasMoved` zeroing.
//! 3. **`isCursor`** ([`is_cursor`]): zero-overhead read-only borrow analysis
//!    eliminating both `Copy` and `Destroy` for non-escaping aliases.
//! 4. **`processScope`** ([`run_arc_pass`]): reverse-order destructor emission
//!    on normal `ScopeExit`, `Return`, and `EarlyExit` (`try`) paths.

pub mod cursor;
pub mod ir;
pub mod liveness;
pub mod ops;
pub mod pass;

pub use cursor::{find_cursors, is_cursor};
pub use ir::{CfgBuilder, CfgFunction, CfgInstr, DefKind, LabelId, Span, UseKind, VarId, VarInfo};
pub use liveness::{is_first_write, is_in_loop, is_last_read};
pub use ops::{AnnotatedInstr, ArcOp, ArcPlan, ArcStats};
pub use pass::run_arc_pass;

#[cfg(test)]
mod tests {
    use super::*;

    const S: Span = Span::new(0, 1);
    const V0: VarId = VarId(0);
    const V1: VarId = VarId(1);
    const V2: VarId = VarId(2);

    fn sink(src: VarId) -> ArcOp {
        ArcOp::Sink {
            src,
            dst: None,
            span: S,
        }
    }
    fn copy(var: VarId) -> ArcOp {
        ArcOp::Copy {
            var,
            span: S,
        }
    }
    fn destroy(var: VarId) -> ArcOp {
        ArcOp::Destroy {
            var,
            span: S,
        }
    }
    fn was_moved(var: VarId) -> ArcOp {
        ArcOp::WasMoved {
            var,
            span: S,
        }
    }

    fn decl(b: &mut CfgBuilder, v: VarId, src: Option<VarId>) -> usize {
        b.emit_def(v, src, DefKind::Decl, S)
    }
    fn consume(b: &mut CfgBuilder, v: VarId) -> usize {
        b.emit_use(v, UseKind::Consume, S)
    }

    fn run_scoped(
        name: &str,
        vars: &[(&str, bool, bool)],
        build: impl FnOnce(&mut CfgBuilder) -> Vec<usize>,
    ) -> (CfgFunction, ArcPlan, usize, Vec<usize>) {
        let mut b = CfgBuilder::new(name);
        for &(n, managed, mutable) in vars {
            b.add_local(n, managed, mutable);
        }
        b.emit_scope_enter(S);
        let pcs = build(&mut b);
        let exit_pc = b.emit_scope_exit(S);
        let func = b.build();
        let plan = run_arc_pass(&func);
        (func, plan, exit_pc, pcs)
    }

    fn assert_counts(plan: &ArcPlan, copies: usize, sinks: usize, destroys: usize, moved: usize) {
        assert_eq!(
            (plan.stats.copies, plan.stats.sinks, plan.stats.destroys, plan.stats.was_moved),
            (copies, sinks, destroys, moved),
        );
    }

    #[test]
    fn arc_scenarios() {
        // 1. linear_last_read_converts_to_sink_and_suppresses_destroy
        let (f, p, _, pcs) = run_scoped("linear_move", &[("a", true, false)], |b| {
            decl(b, V0, None);
            vec![consume(b, V0)]
        });
        assert!(is_last_read(&f, V0, pcs[0]));
        assert_counts(&p, 0, 1, 0, 0);
        assert_eq!(p.stats.suppressed_destroys, 1);
        assert_eq!(p.annotations[pcs[0]].ops, vec![sink(V0)]);

        // 2. non_last_read_emits_copy_then_last_read_emits_sink
        let (f, p, _, pcs) = run_scoped("copy_then_sink", &[("a", true, false)], |b| {
            decl(b, V0, None);
            vec![consume(b, V0), consume(b, V0)]
        });
        assert!(!is_last_read(&f, V0, pcs[0]) && is_last_read(&f, V0, pcs[1]));
        assert_counts(&p, 1, 1, 0, 0);
        assert_eq!(p.annotations[pcs[0]].ops, vec![copy(V0)]);
        assert_eq!(p.annotations[pcs[1]].ops, vec![sink(V0)]);

        // 3. branched_single_arm_move_emits_was_moved_and_keeps_scope_destroy
        let (f, p, exit, pcs) = run_scoped("branched_single_move", &[("a", true, false)], |b| {
            let after = b.create_label();
            decl(b, V0, None);
            b.emit_fork(after, S);
            let u = consume(b, V0);
            b.bind_label(after);
            vec![u]
        });
        assert!(is_last_read(&f, V0, pcs[0]));
        assert_counts(&p, 0, 1, 1, 1);
        assert_eq!(p.annotations[pcs[0]].after, vec![was_moved(V0)]);
        assert_eq!(p.annotations[exit].ops, vec![destroy(V0)]);

        // 4. branched_both_arms_move_suppresses_destroy_and_was_moved
        let (_, p, exit, _) = run_scoped("branched_both_move", &[("a", true, false)], |b| {
            let (els, end) = (b.create_label(), b.create_label());
            decl(b, V0, None);
            b.emit_fork(els, S);
            consume(b, V0);
            b.emit_goto(end, S);
            b.bind_label(els);
            consume(b, V0);
            b.bind_label(end);
            vec![]
        });
        assert_counts(&p, 0, 2, 0, 0);
        assert_eq!(p.stats.suppressed_destroys, 1);
        assert!(p.annotations[exit].ops.is_empty());

        // 5. loop_carried_variable_cannot_sink_inside_loop
        let (f, p, exit, pcs) = run_scoped("loop_carried", &[("a", true, false)], |b| {
            let head = b.create_label();
            decl(b, V0, None);
            b.bind_label(head);
            let u = consume(b, V0);
            b.emit_loop(head, S);
            vec![u]
        });
        assert!(is_in_loop(&f, pcs[0]) && !is_last_read(&f, V0, pcs[0]));
        assert_counts(&p, 1, 0, 1, 0);
        assert_eq!(p.annotations[pcs[0]].ops, vec![copy(V0)]);
        assert_eq!(p.annotations[exit].ops, vec![destroy(V0)]);

        // 6. loop_local_redefined_each_iteration_can_sink
        let (f, p, _, pcs) = run_scoped("loop_local_sink", &[("tmp", true, false)], |b| {
            let head = b.create_label();
            b.bind_label(head);
            b.emit_scope_enter(S);
            decl(b, V0, None);
            let u = consume(b, V0);
            b.emit_scope_exit(S);
            b.emit_loop(head, S);
            vec![u]
        });
        assert!(is_last_read(&f, V0, pcs[0]));
        assert_counts(&p, 0, 1, 0, 0);

        // 7. cursor_borrowing_eliminates_copy_and_destroy
        let (f, p, _, pcs) =
            run_scoped("cursor_ok", &[("owner", true, false), ("c", true, false)], |b| {
                decl(b, V0, None);
                let cd = decl(b, V1, Some(V0));
                b.emit_use(V1, UseKind::Read, S);
                vec![cd]
            });
        assert!(is_cursor(&f, V1) && p.is_cursor(V1) && p.stats.cursor_borrows == 1);
        assert_counts(&p, 0, 0, 1, 0);
        assert_eq!(
            p.annotations[pcs[0]].ops,
            vec![ArcOp::CursorBorrow {
                dst: V1,
                src: V0,
                span: S,
            }]
        );

        // 8. cursor_rejected_when_source_mutated_while_live
        let (f, p, _, _) =
            run_scoped("cursor_invalidated", &[("owner", true, true), ("c", true, false)], |b| {
                decl(b, V0, None);
                decl(b, V1, Some(V0));
                b.emit_def(V0, None, DefKind::Assign, S);
                b.emit_use(V1, UseKind::Read, S);
                vec![]
            });
        assert!(!is_cursor(&f, V1) && !p.is_cursor(V1) && p.stats.cursor_borrows == 0);
        assert_eq!(p.stats.sinks + p.stats.copies, 1);

        // 9. first_write_vs_reassignment_emits_destroy_only_on_reassign
        let (f, p, _, pcs) = run_scoped("first_write_reassign", &[("x", true, true)], |b| {
            let d = decl(b, V0, None);
            let r = b.emit_def(V0, None, DefKind::Assign, S);
            vec![d, r]
        });
        assert!(is_first_write(&f, V0, pcs[0]) && !is_first_write(&f, V0, pcs[1]));
        assert!(p.annotations[pcs[0]].is_first_write && p.annotations[pcs[0]].before.is_empty());
        assert!(!p.annotations[pcs[1]].is_first_write);
        assert_eq!(p.annotations[pcs[1]].before, vec![destroy(V0)]);

        // 10. early_exit_and_scope_exit_destroy_in_reverse_order
        let (_, p, outer, pcs) = run_scoped(
            "early_exit_lifo",
            &[("a", true, false), ("b", true, false), ("c", true, false)],
            |b| {
                let no_err = b.create_label();
                decl(b, V0, None);
                decl(b, V1, None);
                b.emit_scope_enter(S);
                decl(b, V2, None);
                b.emit_fork(no_err, S);
                let early = b.emit_early_exit(S);
                b.bind_label(no_err);
                let inner = b.emit_scope_exit(S);
                vec![early, inner]
            },
        );
        assert_eq!(p.annotations[pcs[0]].ops, vec![destroy(V2), destroy(V1), destroy(V0)]);
        assert_eq!(p.annotations[pcs[1]].ops, vec![destroy(V2)]);
        assert_eq!(p.annotations[outer].ops, vec![destroy(V1), destroy(V0)]);

        // 11. return_moves_returned_local_and_destroys_others_in_reverse_order
        let (_, p, _, pcs) =
            run_scoped("return_move", &[("a", true, false), ("b", true, false)], |b| {
                decl(b, V0, None);
                decl(b, V1, None);
                vec![b.emit_return(Some(V0), S)]
            });
        assert_eq!(p.annotations[pcs[0]].ops, vec![sink(V0)]);
        assert_eq!(p.annotations[pcs[0]].after, vec![destroy(V1)]);

        // 12. alias_prevents_unsafe_last_read_move
        let (f, p, _, pcs) =
            run_scoped("alias_safety", &[("a", true, false), ("b", true, false)], |b| {
                b.add_alias(V0, V1);
                decl(b, V0, None);
                let c = consume(b, V0);
                b.emit_use(V1, UseKind::Read, S);
                vec![c]
            });
        assert!(!is_last_read(&f, V0, pcs[0]));
        assert_counts(&p, 1, 0, 1, 0);

        // 13. value_types_emit_zero_arc_ops
        let (_, p, _, _) = run_scoped("value_types", &[("x", false, true)], |b| {
            decl(b, V0, None);
            consume(b, V0);
            b.emit_def(V0, None, DefKind::Assign, S);
            vec![]
        });
        assert!(p.all_ops().is_empty());
    }
}
