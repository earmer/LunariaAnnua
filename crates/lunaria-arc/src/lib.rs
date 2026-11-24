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

    #[test]
    fn linear_last_read_converts_to_sink_and_suppresses_destroy() {
        // {
        //     let a = new_obj()
        //     consume(a)
        // }
        let mut b = CfgBuilder::new("linear_move");
        let a = b.add_local("a", true, false);

        b.emit_scope_enter(S);
        b.emit_def(a, None, DefKind::Decl, S);
        let use_pc = b.emit_use(a, UseKind::Consume, S);
        b.emit_scope_exit(S);

        let func = b.build();
        assert!(is_last_read(&func, a, use_pc));

        let plan = run_arc_pass(&func);
        assert_eq!(plan.stats.copies, 0);
        assert_eq!(plan.stats.sinks, 1);
        assert_eq!(plan.stats.destroys, 0);
        assert_eq!(plan.stats.was_moved, 0);
        assert_eq!(plan.stats.suppressed_destroys, 1);
        assert_eq!(
            plan.annotations[use_pc].ops,
            vec![ArcOp::Sink {
                src: a,
                dst: None,
                span: S,
            }]
        );
    }

    #[test]
    fn non_last_read_emits_copy_then_last_read_emits_sink() {
        // {
        //     let a = new_obj()
        //     consume(a)  // not last read -> Copy
        //     consume(a)  // last read -> Sink
        // }
        let mut b = CfgBuilder::new("copy_then_sink");
        let a = b.add_local("a", true, false);

        b.emit_scope_enter(S);
        b.emit_def(a, None, DefKind::Decl, S);
        let first_use = b.emit_use(a, UseKind::Consume, S);
        let second_use = b.emit_use(a, UseKind::Consume, S);
        b.emit_scope_exit(S);

        let func = b.build();
        assert!(!is_last_read(&func, a, first_use));
        assert!(is_last_read(&func, a, second_use));

        let plan = run_arc_pass(&func);
        assert_eq!(plan.stats.copies, 1);
        assert_eq!(plan.stats.sinks, 1);
        assert_eq!(plan.stats.destroys, 0);
        assert_eq!(plan.stats.was_moved, 0);
        assert_eq!(
            plan.annotations[first_use].ops,
            vec![ArcOp::Copy {
                var: a,
                span: S
            }]
        );
        assert_eq!(
            plan.annotations[second_use].ops,
            vec![ArcOp::Sink {
                src: a,
                dst: None,
                span: S,
            }]
        );
    }

    #[test]
    fn branched_single_arm_move_emits_was_moved_and_keeps_scope_destroy() {
        // {
        //     let a = new_obj()
        //     if cond then
        //         consume(a)  // Sink + WasMoved(a)
        //     end
        // } // Destroy(a) needed for the non-taken branch
        let mut b = CfgBuilder::new("branched_single_move");
        let a = b.add_local("a", true, false);
        let after_if = b.create_label();

        b.emit_scope_enter(S);
        b.emit_def(a, None, DefKind::Decl, S);
        b.emit_fork(after_if, S);
        let consume_pc = b.emit_use(a, UseKind::Consume, S);
        b.bind_label(after_if);
        let exit_pc = b.emit_scope_exit(S);

        let func = b.build();
        assert!(is_last_read(&func, a, consume_pc));

        let plan = run_arc_pass(&func);
        assert_eq!(plan.stats.copies, 0);
        assert_eq!(plan.stats.sinks, 1);
        assert_eq!(plan.stats.was_moved, 1);
        assert_eq!(plan.stats.destroys, 1);
        assert_eq!(
            plan.annotations[consume_pc].after,
            vec![ArcOp::WasMoved {
                var: a,
                span: S
            }]
        );
        assert_eq!(
            plan.annotations[exit_pc].ops,
            vec![ArcOp::Destroy {
                var: a,
                span: S
            }]
        );
    }

    #[test]
    fn branched_both_arms_move_suppresses_destroy_and_was_moved() {
        // {
        //     let a = new_obj()
        //     if cond then
        //         consume(a)
        //     else
        //         consume(a)
        //     end
        // } // Both paths moved `a` -> Destroy suppressed, no WasMoved needed
        let mut b = CfgBuilder::new("branched_both_move");
        let a = b.add_local("a", true, false);
        let else_lbl = b.create_label();
        let end_lbl = b.create_label();

        b.emit_scope_enter(S);
        b.emit_def(a, None, DefKind::Decl, S);
        b.emit_fork(else_lbl, S);
        b.emit_use(a, UseKind::Consume, S);
        b.emit_goto(end_lbl, S);
        b.bind_label(else_lbl);
        b.emit_use(a, UseKind::Consume, S);
        b.bind_label(end_lbl);
        let exit_pc = b.emit_scope_exit(S);

        let func = b.build();
        let plan = run_arc_pass(&func);
        assert_eq!(plan.stats.copies, 0);
        assert_eq!(plan.stats.sinks, 2);
        assert_eq!(plan.stats.destroys, 0);
        assert_eq!(plan.stats.was_moved, 0);
        assert_eq!(plan.stats.suppressed_destroys, 1);
        assert!(plan.annotations[exit_pc].ops.is_empty());
    }

    #[test]
    fn loop_carried_variable_cannot_sink_inside_loop() {
        // {
        //     let a = new_obj()
        //     while cond do
        //         consume(a)  // Next iteration reads `a` -> MUST Copy, NOT Sink!
        //     end
        // } // Destroy(a)
        let mut b = CfgBuilder::new("loop_carried");
        let a = b.add_local("a", true, false);
        let loop_head = b.create_label();

        b.emit_scope_enter(S);
        b.emit_def(a, None, DefKind::Decl, S);
        b.bind_label(loop_head);
        let use_pc = b.emit_use(a, UseKind::Consume, S);
        b.emit_loop(loop_head, S);
        let exit_pc = b.emit_scope_exit(S);

        let func = b.build();
        assert!(is_in_loop(&func, use_pc));
        assert!(!is_last_read(&func, a, use_pc));

        let plan = run_arc_pass(&func);
        assert_eq!(plan.stats.copies, 1);
        assert_eq!(plan.stats.sinks, 0);
        assert_eq!(plan.stats.destroys, 1);
        assert_eq!(
            plan.annotations[use_pc].ops,
            vec![ArcOp::Copy {
                var: a,
                span: S
            }]
        );
        assert_eq!(
            plan.annotations[exit_pc].ops,
            vec![ArcOp::Destroy {
                var: a,
                span: S
            }]
        );
    }

    #[test]
    fn loop_local_redefined_each_iteration_can_sink() {
        // {
        //     while cond do
        //         {
        //             let tmp = new_obj()
        //             consume(tmp)  // Safe to Sink: redefined before next read
        //         }
        //     end
        // }
        let mut b = CfgBuilder::new("loop_local_sink");
        let tmp = b.add_local("tmp", true, false);
        let loop_head = b.create_label();

        b.emit_scope_enter(S);
        b.bind_label(loop_head);
        b.emit_scope_enter(S);
        b.emit_def(tmp, None, DefKind::Decl, S);
        let use_pc = b.emit_use(tmp, UseKind::Consume, S);
        b.emit_scope_exit(S);
        b.emit_loop(loop_head, S);
        b.emit_scope_exit(S);

        let func = b.build();
        assert!(is_last_read(&func, tmp, use_pc));

        let plan = run_arc_pass(&func);
        assert_eq!(plan.stats.copies, 0);
        assert_eq!(plan.stats.sinks, 1);
        assert_eq!(plan.stats.destroys, 0);
    }

    #[test]
    fn cursor_borrowing_eliminates_copy_and_destroy() {
        // {
        //     let owner = new_obj()
        //     let c = owner   // cursor: immutable, read-only, owner not mutated while c live
        //     read(c)
        // }
        let mut b = CfgBuilder::new("cursor_ok");
        let owner = b.add_local("owner", true, false);
        let c = b.add_local("c", true, false);

        b.emit_scope_enter(S);
        b.emit_def(owner, None, DefKind::Decl, S);
        let cursor_def = b.emit_def(c, Some(owner), DefKind::Decl, S);
        b.emit_use(c, UseKind::Read, S);
        b.emit_scope_exit(S);

        let func = b.build();
        assert!(is_cursor(&func, c));

        let plan = run_arc_pass(&func);
        assert!(plan.is_cursor(c));
        assert_eq!(plan.stats.cursor_borrows, 1);
        assert_eq!(plan.stats.copies, 0);
        // Only `owner` is destroyed, never `c`.
        assert_eq!(plan.stats.destroys, 1);
        assert_eq!(
            plan.annotations[cursor_def].ops,
            vec![ArcOp::CursorBorrow {
                dst: c,
                src: owner,
                span: S,
            }]
        );
    }

    #[test]
    fn cursor_rejected_when_source_mutated_while_live() {
        // {
        //     var owner = new_obj()
        //     let c = owner
        //     owner = new_obj()  // mutates source while `c` is still read below!
        //     read(c)
        // }
        let mut b = CfgBuilder::new("cursor_invalidated");
        let owner = b.add_local("owner", true, true);
        let c = b.add_local("c", true, false);

        b.emit_scope_enter(S);
        b.emit_def(owner, None, DefKind::Decl, S);
        b.emit_def(c, Some(owner), DefKind::Decl, S);
        b.emit_def(owner, None, DefKind::Assign, S);
        b.emit_use(c, UseKind::Read, S);
        b.emit_scope_exit(S);

        let func = b.build();
        assert!(!is_cursor(&func, c));

        let plan = run_arc_pass(&func);
        assert!(!plan.is_cursor(c));
        assert_eq!(plan.stats.cursor_borrows, 0);
        // `c` must copy or sink `owner`, and both `c` and `owner` are properly managed.
        assert_eq!(plan.stats.sinks + plan.stats.copies, 1);
    }

    #[test]
    fn first_write_vs_reassignment_emits_destroy_only_on_reassign() {
        // {
        //     var x = new_obj()  // Decl -> nfFirstWrite (no Destroy)
        //     x = new_obj()      // Assign -> NOT first write (Destroy old x before write)
        // }
        let mut b = CfgBuilder::new("first_write_reassign");
        let x = b.add_local("x", true, true);

        b.emit_scope_enter(S);
        let decl_pc = b.emit_def(x, None, DefKind::Decl, S);
        let reassign_pc = b.emit_def(x, None, DefKind::Assign, S);
        b.emit_scope_exit(S);

        let func = b.build();
        assert!(is_first_write(&func, x, decl_pc));
        assert!(!is_first_write(&func, x, reassign_pc));

        let plan = run_arc_pass(&func);
        assert!(plan.annotations[decl_pc].is_first_write);
        assert!(plan.annotations[decl_pc].before.is_empty());
        assert!(!plan.annotations[reassign_pc].is_first_write);
        assert_eq!(
            plan.annotations[reassign_pc].before,
            vec![ArcOp::Destroy {
                var: x,
                span: S
            }]
        );
    }

    #[test]
    fn early_exit_and_scope_exit_destroy_in_reverse_order() {
        // {
        //     let a = new_obj()
        //     let b = new_obj()
        //     {
        //         let c = new_obj()
        //         if err then try_early_exit()  // Destroy c, b, a
        //     } // Destroy c
        // } // Destroy b, a
        let mut b = CfgBuilder::new("early_exit_lifo");
        let va = b.add_local("a", true, false);
        let vb = b.add_local("b", true, false);
        let vc = b.add_local("c", true, false);
        let no_err = b.create_label();

        b.emit_scope_enter(S);
        b.emit_def(va, None, DefKind::Decl, S);
        b.emit_def(vb, None, DefKind::Decl, S);
        b.emit_scope_enter(S);
        b.emit_def(vc, None, DefKind::Decl, S);
        b.emit_fork(no_err, S);
        let early_pc = b.emit_early_exit(S);
        b.bind_label(no_err);
        let inner_exit = b.emit_scope_exit(S);
        let outer_exit = b.emit_scope_exit(S);

        let func = b.build();
        let plan = run_arc_pass(&func);

        assert_eq!(
            plan.annotations[early_pc].ops,
            vec![
                ArcOp::Destroy {
                    var: vc,
                    span: S
                },
                ArcOp::Destroy {
                    var: vb,
                    span: S
                },
                ArcOp::Destroy {
                    var: va,
                    span: S
                },
            ]
        );
        assert_eq!(
            plan.annotations[inner_exit].ops,
            vec![ArcOp::Destroy {
                var: vc,
                span: S
            }]
        );
        assert_eq!(
            plan.annotations[outer_exit].ops,
            vec![
                ArcOp::Destroy {
                    var: vb,
                    span: S
                },
                ArcOp::Destroy {
                    var: va,
                    span: S
                },
            ]
        );
    }

    #[test]
    fn return_moves_returned_local_and_destroys_others_in_reverse_order() {
        // {
        //     let a = new_obj()
        //     let b = new_obj()
        //     return a  // Sink(a), then Destroy(b)
        // }
        let mut b = CfgBuilder::new("return_move");
        let va = b.add_local("a", true, false);
        let vb = b.add_local("b", true, false);

        b.emit_scope_enter(S);
        b.emit_def(va, None, DefKind::Decl, S);
        b.emit_def(vb, None, DefKind::Decl, S);
        let ret_pc = b.emit_return(Some(va), S);
        b.emit_scope_exit(S);

        let func = b.build();
        let plan = run_arc_pass(&func);

        assert_eq!(
            plan.annotations[ret_pc].ops,
            vec![ArcOp::Sink {
                src: va,
                dst: None,
                span: S,
            }]
        );
        assert_eq!(
            plan.annotations[ret_pc].after,
            vec![ArcOp::Destroy {
                var: vb,
                span: S
            }]
        );
    }

    #[test]
    fn alias_prevents_unsafe_last_read_move() {
        // a and b may alias; reading b after consuming a means a is NOT last read.
        let mut b = CfgBuilder::new("alias_safety");
        let va = b.add_local("a", true, false);
        let vb = b.add_local("b", true, false);
        b.add_alias(va, vb);

        b.emit_scope_enter(S);
        b.emit_def(va, None, DefKind::Decl, S);
        let consume_pc = b.emit_use(va, UseKind::Consume, S);
        b.emit_use(vb, UseKind::Read, S);
        b.emit_scope_exit(S);

        let func = b.build();
        assert!(!is_last_read(&func, va, consume_pc));

        let plan = run_arc_pass(&func);
        assert_eq!(plan.stats.copies, 1);
        assert_eq!(plan.stats.sinks, 0);
    }

    #[test]
    fn value_types_emit_zero_arc_ops() {
        let mut b = CfgBuilder::new("value_types");
        let x = b.add_local("x", false, true);

        b.emit_scope_enter(S);
        b.emit_def(x, None, DefKind::Decl, S);
        b.emit_use(x, UseKind::Consume, S);
        b.emit_def(x, None, DefKind::Assign, S);
        b.emit_scope_exit(S);

        let func = b.build();
        let plan = run_arc_pass(&func);
        assert!(plan.all_ops().is_empty());
    }
}
