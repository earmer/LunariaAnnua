//! VM trap semantics, stack traces, `Vm::reset`, bounds enforcement, and fast/checked path parity.

mod common;

use common::{abc, ad, fn_meta, halt, imm, run_code};
use lunaria_vm::Opcode::*;
use lunaria_vm::arc::ARC_FLAG_IMMORTAL;
use lunaria_vm::{
    DEFAULT_CTX_CAP, DebugInfo, FMT_KIND_I64, FmtSpec, HostRegistry, Instruction, LunaStr,
    MAX_CALL_DEPTH, Module, STATUS_TRAP_OOB, STATUS_YIELDED, Vm, VmConfig, VmStatus,
};

fn build_two_frame_debug_module() -> Module {
    let mut dbg = DebugInfo::default();
    dbg.files.push("main.luna".to_owned());
    dbg.files.push("helper.luna".to_owned());
    dbg.func_names.push("main".to_owned());
    dbg.func_names.push("helper.boom".to_owned());
    dbg.push_line(0, 0, 8);
    dbg.push_line(1, 0, 9);
    dbg.push_line(3, 1, 14);
    dbg.push_line(4, 1, 15);

    let mut module = Module::new(
        vec![fn_meta(0, 0, 4), fn_meta(3, 0, 4)],
        vec![],
        vec![
            imm(0, 10),
            abc(Call, 2, 1, 0), // pc 1
            halt(),             // pc 2
            ad(CallHost, 0, 0), // pc 3
            imm(1, 0),          // pc 4
            abc(DivI64, 0, 0, 1),
            abc(Ret, 0, 0, 0),
        ],
    )
    .with_host_imports(vec!["fail_host".to_owned()]);
    module.debug = Some(dbg);
    module
}

fn build_recursive_countdown_module() -> Module {
    Module::new(
        vec![fn_meta(0, 1, 4)],
        vec![],
        vec![
            abc(JmpUnlessEqImm, 0, 0, 3),
            imm(1, 0),
            abc(Ret, 1, 0, 0),
            abc(AddI64Imm, 4, 0, (-1_i8) as u8),
            abc(Call, 4, 0, 1),
            abc(AddI64Imm, 1, 1, 1),
            abc(Ret, 1, 0, 0),
        ],
    )
}

#[test]
fn fuel_trap_on_infinite_loop() {
    let mut vm =
        Vm::new(&Module::new(vec![], vec![], vec![abc(Nop, 0, 0, 0), Instruction::e(JmpBack, -1)]));
    vm.set_fuel(5);
    assert_eq!(vm.run(0), VmStatus::TrapFuel);
    assert_eq!(vm.fuel(), 0);
}

#[test]
fn div_by_zero_traps_oob() {
    run_code(vec![imm(0, 10), imm(1, 0), abc(DivI64, 2, 0, 1), halt()], VmStatus::TrapOob);
}

#[test]
fn bad_const_index_traps_oob() {
    run_code(vec![ad(LoadConst, 0, 99), halt()], VmStatus::TrapOob);
}

#[test]
fn dispatch_fallthrough_without_halt_traps_oob() {
    run_code(vec![abc(Nop, 0, 0, 0)], VmStatus::TrapOob);
}

#[test]
fn dispatch_checks_shifted_register_window_bounds() {
    for (frame_slots, dst, status) in
        [(1, 0, VmStatus::Ok), (1, 1, VmStatus::TrapOob), (2, 0, VmStatus::TrapOob)]
    {
        let mut vm = Vm::with_config(
            &Module::new(
                vec![fn_meta(2, 0, frame_slots)],
                vec![],
                vec![abc(Call, 1, 0, 0), halt(), imm(dst, 9), abc(Ret, 0, 0, 0)],
            ),
            VmConfig {
                regs_cap: 2,
                ..VmConfig::default()
            },
        );
        assert_eq!(vm.run(0), status);
    }
}

#[test]
fn compare_branches_check_aux_and_taken_target() {
    let branch = abc(JmpUnlessLtI64, 0, 1, 0);
    let bad_target = Instruction::ad_signed(Nop, 0, i16::MAX);
    run_code(vec![branch], VmStatus::TrapOob);
    run_code(vec![branch, bad_target, halt()], VmStatus::TrapOob);
    run_code(vec![imm(0, -1), branch, bad_target, halt()], VmStatus::Ok);
}

#[test]
fn conditional_backedge_charges_fuel_before_fallthrough() {
    let code = vec![abc(LoopIfLtI64, 0, 1, 0), halt()];
    let mut vm = Vm::new(&Module::new(vec![], vec![], code));
    vm.set_fuel(0);
    assert_eq!(vm.run(0), VmStatus::TrapFuel);
    assert_eq!(vm.fuel(), 0);
    vm.set_fuel(2);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.fuel(), 1);

    run_code(vec![abc(LoopIfLtI64Const, 0, 0, 0), halt()], VmStatus::TrapOob);
}

#[test]
fn jmp_unless_imm_oob_and_zero_offset_trap() {
    for op in [JmpUnlessLtI64Imm, JmpUnlessEqImm] {
        run_code(vec![imm(0, 5), abc(op, 0, 2, 50), halt()], VmStatus::TrapOob);
        run_code(vec![imm(0, 5), abc(op, 0, 0, 0), halt()], VmStatus::TrapOob);
    }
}

#[test]
fn stack_trace_renders_debug_symbols_on_host_error() {
    let module = build_two_frame_debug_module();
    let mut reg = HostRegistry::new();
    reg.register("fail_host", |_| Err(STATUS_TRAP_OOB));
    let mut vm = Vm::new(&module);
    vm.bind_hosts(&reg).unwrap();
    assert_eq!(vm.run(0), VmStatus::TrapOob);
    let trace = vm.stack_trace();
    assert_eq!(trace.frames.len(), 2);
    let rendered = trace.to_string();
    assert!(rendered.contains("runtime trap: TrapOob"), "{rendered}");
    assert!(rendered.contains("at helper.boom (helper.luna:14)"), "{rendered}");
    assert!(rendered.contains("at main (main.luna:9)"), "{rendered}");
}

#[test]
fn stack_trace_renders_fn_offsets_when_stripped() {
    let mut stripped = build_two_frame_debug_module();
    stripped.debug = None;
    let mut reg = HostRegistry::new();
    reg.register("fail_host", |_| Err(STATUS_TRAP_OOB));
    let mut vm = Vm::new(&stripped);
    vm.bind_hosts(&reg).unwrap();
    assert_eq!(vm.run(0), VmStatus::TrapOob);
    let rendered = vm.stack_trace().to_string();
    assert!(rendered.contains("at fn#1 (+0x0000)"), "{rendered}");
    assert!(rendered.contains("at fn#0 (+0x0001)"), "{rendered}");
}

#[test]
fn stack_trace_records_fuel_trap_location() {
    let module = build_two_frame_debug_module();
    let mut ok_reg = HostRegistry::new();
    ok_reg.register("fail_host", |_| Ok(()));
    let mut vm = Vm::new(&module);
    vm.bind_hosts(&ok_reg).unwrap();
    vm.set_fuel(1); // traps on OP_CALL at pc 1
    assert_eq!(vm.run(0), VmStatus::TrapFuel);
    assert_eq!(vm.stack_trace().status, VmStatus::TrapFuel);
    assert_eq!(vm.stack_trace().frames[0].line, Some(9));
}

#[test]
fn recursion_overflow_reclaims_arc_and_zeroes_regs() {
    let rec_mod = Module::new(
        vec![fn_meta(0, 0, 4)],
        vec![16],
        vec![
            ad(LoadConst, 0, 0),
            abc(ArcAlloc, 1, 0, 0),
            abc(Call, 2, 0, 2),
            abc(Release, 1, 0, 0),
            halt(),
        ],
    );
    let mut vm = Vm::new(&rec_mod);
    assert_eq!(vm.run(0), VmStatus::TrapOob);
    assert_eq!(vm.arc_live_count(), 0);
    assert_eq!(vm.reg(1), Some(0));
    assert_eq!(vm.run(0), VmStatus::TrapOob);
    assert_eq!(vm.arc_live_count(), 0);
}

#[test]
fn host_panic_reclaims_arc_and_fmt_builders() {
    let spec_plain = FmtSpec::default().pack();
    let panic_mod = Module::new(
        vec![fn_meta(0, 0, 16)],
        vec![32, 123_456_789_012_345_i64 as u64],
        vec![
            ad(LoadConst, 0, 0),
            abc(ArcAlloc, 1, 0, 0),
            abc(ArrayNew, 2, 1, 0),
            abc(MapNew, 3, 1, 0),
            abc(FmtNew, 4, 0, 0),
            abc(FmtPush, 4, 1, FMT_KIND_I64),
            Instruction(spec_plain),
            abc(FmtPush, 4, 1, FMT_KIND_I64),
            Instruction(spec_plain),
            abc(FmtFinish, 5, 4, 0),
            ad(CallHost, 7, 0),
            halt(),
        ],
    )
    .with_host_imports(vec!["boom".to_owned()]);
    let mut reg = HostRegistry::new();
    reg.register("boom", |_| panic!("simulated host panic"));
    let mut vm = Vm::new(&panic_mod);
    vm.bind_hosts(&reg).unwrap();
    assert_eq!(vm.run(0), VmStatus::TrapOob);
    assert_eq!(vm.arc_live_count(), 0);
    assert_eq!(vm.arc_heap().live_fmt_builders(), 0);
}

#[test]
fn vm_str_slice_invalid_bounds_and_utf8_traps_oob() {
    let utf8_long = "🦀_lunaria_heap_utf8_string";
    for (start, end) in [(1, 4), (0, 999)] {
        let m = Module::new(
            vec![],
            vec![],
            vec![imm(2, start), imm(3, end), abc(StrSlice, 4, 0, 2), halt()],
        );
        let mut vm = Vm::new(&m);
        let [lo, hi] = LunaStr::from_str(utf8_long, vm.arc_heap_mut()).slots();
        vm.set_reg(0, lo);
        vm.set_reg(1, hi);
        assert_eq!(vm.run(0), VmStatus::TrapOob);
        assert_eq!(vm.arc_live_count(), 0);
    }
}

#[test]
fn ctx_stack_underflow_and_overflow_traps() {
    run_code(vec![abc(CtxPop, 0, 0, 0), halt()], VmStatus::TrapOob);
    let mut push_code = vec![abc(CtxPush, 0, 0, 0); DEFAULT_CTX_CAP + 1];
    push_code.push(halt());
    run_code(push_code, VmStatus::TrapOom);
}

#[test]
fn vm_reuse_after_yield_preserves_host_staged_str() {
    let m = Module::new(
        vec![fn_meta(0, 0, 4), fn_meta(2, 2, 4)],
        vec![],
        vec![abc(Yield, 1, 0, 0), halt(), abc(StrLen, 2, 0, 0), abc(StrRelease, 0, 0, 0), halt()],
    );
    let mut vm = Vm::new(&m);
    assert_eq!(vm.run(0), VmStatus::Yielded);

    let s = "host_staged_heap_string_over_14b";
    let [lo, hi] = LunaStr::from_str(s, vm.arc_heap_mut()).slots();
    vm.set_reg(0, lo);
    vm.set_reg(1, hi);
    assert_eq!(vm.run(2), VmStatus::Ok);
    assert_eq!(vm.reg(2), Some(s.len() as u64));
    assert_eq!(vm.arc_live_count(), 0);
}

#[test]
fn vm_reset_clears_arc_heap_and_zeroes_regs() {
    let m = Module::new(vec![], vec![], vec![imm(2, 99), halt()]);
    let mut vm = Vm::new(&m);
    assert_eq!(vm.run(0), VmStatus::Ok);
    let _ = LunaStr::from_str("host_staged_heap_string_over_14b", vm.arc_heap_mut());
    assert_eq!(vm.arc_live_count(), 1);
    vm.reset();
    assert_eq!(vm.arc_live_count(), 0);
    assert_eq!(vm.reg(2), Some(0));
}

#[test]
fn fast_path_nested_callee_traps_sync_frames_and_preserve_func_id() {
    let cases: &[(&str, Instruction, VmConfig, VmStatus)] = &[
        (
            "OP_ARRAY_NEW OOM",
            abc(ArrayNew, 0, 1, 0),
            VmConfig {
                max_heap_bytes: 0,
                ..VmConfig::default()
            },
            VmStatus::TrapOom,
        ),
        (
            "OP_MAP_INSERT OOM",
            abc(MapInsert, 0, 1, 2),
            VmConfig {
                max_heap_bytes: 0,
                ..VmConfig::default()
            },
            VmStatus::TrapOom,
        ),
        (
            "OP_CTX_PUSH OOM",
            abc(CtxPush, 0, 0, 0),
            VmConfig {
                ctx_cap: 0,
                ..VmConfig::default()
            },
            VmStatus::TrapOom,
        ),
        ("op_invalid", Instruction(0xFE), VmConfig::default(), VmStatus::TrapOob),
    ];

    for &(label, trap_insn, cfg, expected) in cases {
        let funcs = vec![fn_meta(0, 0, 4), fn_meta(2, 0, 4), fn_meta(4, 0, 4)];
        let code = vec![
            abc(Call, 4, 1, 0),
            halt(),
            abc(Call, 4, 2, 0),
            abc(Ret, 0, 0, 0),
            trap_insn,
            abc(Ret, 0, 0, 0),
        ];
        let module = Module::new(funcs, vec![], code);
        let mut vm = Vm::with_config(&module, cfg);
        assert_eq!(vm.run(0), expected, "case {label}");
        let trace = vm.stack_trace();
        assert_eq!(trace.status, expected, "case {label}");
        let fn_ids: Vec<Option<u32>> = trace.frames.iter().map(|f| f.fn_id).collect();
        assert_eq!(fn_ids, vec![Some(2), Some(1), Some(0)], "case {label}");
        assert_eq!(vm.arc_live_count(), 0, "case {label}");
    }
}

#[test]
fn load_store_field_rejects_non_bytes_arc_handles() {
    for ctor in [abc(ArrayNew, 1, 1, 0), abc(MapNew, 1, 1, 0)] {
        for op in [LoadField, StoreField] {
            let vm =
                run_code(vec![ctor, imm(2, 0x1234), abc(op, 2, 1, 0), halt()], VmStatus::TrapOob);
            assert_eq!(vm.arc_live_count(), 0);
        }
    }
}

#[test]
fn arr_get1_set1_rejects_multi_slot_array() {
    for op in [ArrGet1, ArrSet1] {
        let vm = run_code(
            vec![
                abc(ArrayNew, 0, 2, 0),
                imm(1, 11),
                imm(2, 22),
                abc(ArrayPush, 0, 1, 2),
                imm(3, 0),
                abc(op, 4, 0, 3),
                halt(),
            ],
            VmStatus::TrapOob,
        );
        assert_eq!(vm.arc_live_count(), 0);
    }
}

#[test]
fn fast_and_checked_path_parity_on_recursive_countdown() {
    let module = build_recursive_countdown_module();
    for regs_cap in [128_usize, 520, 4096] {
        let mut vm = Vm::with_config(
            &module,
            VmConfig {
                regs_cap,
                ..VmConfig::default()
            },
        );
        vm.set_reg(0, 20);
        assert_eq!(vm.run(0), VmStatus::Ok, "regs_cap={regs_cap}");
        assert_eq!(vm.reg(0), Some(20), "regs_cap={regs_cap}");
    }
}

#[test]
fn fast_and_checked_path_parity_on_max_call_depth() {
    let module = build_recursive_countdown_module();
    for regs_cap in [4096_usize, 256] {
        let mut vm = Vm::with_config(
            &module,
            VmConfig {
                regs_cap,
                frames_cap: MAX_CALL_DEPTH,
                ..VmConfig::default()
            },
        );
        vm.set_reg(0, 300);
        assert_eq!(vm.run(0), VmStatus::TrapOob, "regs_cap={regs_cap}");
    }
}

#[test]
fn map_opcodes_reject_oob_slot_and_mismatched_key_kind() {
    let map_oob_insert = Module::new(
        vec![],
        vec![],
        vec![abc(MapNew, 0, 2, 0), imm(1, 42), abc(MapInsert, 0, 1, 15), halt()],
    );
    let mut mvm = Vm::with_config(
        &map_oob_insert,
        VmConfig {
            regs_cap: 16,
            ..VmConfig::default()
        },
    );
    assert_eq!(mvm.run(0), VmStatus::TrapOob);

    run_code(
        vec![abc(MapNew, 0, 2, 0), imm(1, 42), abc(MapGet, 2, 0, 1), halt()],
        VmStatus::TrapOob,
    );

    run_code(
        vec![abc(MapNew, 0, 1, 0), abc(MapFind, 1, 0, 2), abc(Nop, 1, 0, 0), halt()],
        VmStatus::TrapOob,
    );
}

#[test]
fn vm_multi_run_and_trap_recovery_zeroes_arc_heap_arena_and_ctx() {
    let mut constants = Vec::new();
    let s = "heap_string_over_14_bytes_for_arc_tracking";
    constants.push(s.len() as u64);
    for chunk in s.as_bytes().chunks(8) {
        let mut word = [0u8; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        constants.push(u64::from_le_bytes(word));
    }

    // Entry 0: allocates arena + array + map + heap str + pushes ctx, then divides by zero -> TrapOob.
    // Entry 10: clean run returning 77.
    let mut code = vec![
        imm(0, 32),
        abc(ArenaAlloc, 1, 0, 3),
        abc(ArrayNew, 2, 1, 0),
        imm(3, 123),
        abc(ArrayPush, 2, 3, 1),
        abc(MapNew, 4, 0, 1),
        abc(MapInsert, 4, 3, 3),
        ad(LoadStr, 5, 0),
        abc(CtxPush, 3, 0, 0),
        imm(7, 0),
        abc(DivI64, 8, 3, 7), // traps TrapOob
        halt(),
    ];
    let ok_pc = code.len() as u32;
    code.push(imm(0, 77));
    code.push(halt());

    let module = Module::new(vec![], constants, code);
    let mut vm = Vm::new(&module);

    assert_eq!(vm.run(0), VmStatus::TrapOob);
    assert_eq!(vm.arc_heap().live_count(), 0);
    assert_eq!(vm.arc_heap().allocated_bytes(), 0);
    assert_eq!(vm.frame_arena().used(), 0);

    // Second run on the same VM after reset must succeed cleanly with zero leaked state.
    vm.reset();
    assert_eq!(vm.run(ok_pc), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(77));
    assert_eq!(vm.arc_heap().live_count(), 0);
    assert_eq!(vm.arc_heap().allocated_bytes(), 0);
    assert_eq!(vm.frame_arena().used(), 0);
}

#[test]
fn load_store_field_rejects_heap_string_and_array_ops_reject_map() {
    let mut constants = Vec::new();
    let s = "immutable_heap_string_1234567890";
    constants.push(s.len() as u64);
    for chunk in s.as_bytes().chunks(8) {
        let mut word = [0u8; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        constants.push(u64::from_le_bytes(word));
    }

    // LoadField / StoreField on ARC_KIND_STRING must trap OOB.
    let load_str_field = Module::new(
        vec![],
        constants.clone(),
        vec![ad(LoadStr, 0, 0), abc(LoadField, 2, 0, 0), halt()],
    );
    let mut vm1 = Vm::new(&load_str_field);
    assert_eq!(vm1.run(0), VmStatus::TrapOob);

    let store_str_field = Module::new(
        vec![],
        constants,
        vec![ad(LoadStr, 0, 0), imm(2, 99), abc(StoreField, 2, 0, 0), halt()],
    );
    let mut vm2 = Vm::new(&store_str_field);
    assert_eq!(vm2.run(0), VmStatus::TrapOob);

    // ArrayLoad / ArrayStore / ArraySlice on ARC_KIND_MAP must trap OOB.
    run_code(
        vec![abc(MapNew, 0, 0, 1), imm(1, 0), abc(ArrayLoad, 2, 0, 1), abc(Nop, 1, 0, 0), halt()],
        VmStatus::TrapOob,
    );
    run_code(
        vec![
            abc(MapNew, 0, 0, 1),
            imm(1, 0),
            imm(2, 42),
            abc(ArrayStore, 0, 1, 2),
            abc(Nop, 1, 0, 0),
            halt(),
        ],
        VmStatus::TrapOob,
    );
    run_code(
        vec![
            abc(MapNew, 0, 0, 1),
            imm(1, 0),
            imm(2, 1),
            abc(ArraySlice, 3, 0, 1),
            abc(Nop, 2, 0, 0),
            halt(),
        ],
        VmStatus::TrapOob,
    );
}

#[test]
fn arc_refcount_saturates_to_immortal_and_guards_underflow() {
    let mut heap = lunaria_vm::ArcHeap::new();
    let ptr = heap.try_alloc_zeroed(16).expect("alloc");
    unsafe {
        (*ptr).rc = u32::MAX;
    }
    heap.rc_inc(ptr);
    unsafe {
        assert_eq!((*ptr).rc, u32::MAX);
        assert_ne!((*ptr).flags & ARC_FLAG_IMMORTAL, 0);
    }
    heap.rc_dec(ptr);
    assert_eq!(heap.live_count(), 1, "immortal object must not be freed on rc_dec");

    // Underflow guard: rc == 0 must not wrap to u32::MAX.
    let ptr2 = heap.try_alloc_zeroed(16).expect("alloc2");
    unsafe {
        (*ptr2).rc = 0;
    }
    heap.rc_dec(ptr2);
    unsafe {
        assert_eq!((*ptr2).rc, 0);
    }
    assert_eq!(heap.live_count(), 2);
}

#[test]
fn host_fn_returning_status_yielded_is_rejected() {
    let mut host = HostRegistry::new();
    host.register("bad_yield", |_| Err(STATUS_YIELDED));
    let mut module = Module::new(vec![], vec![], vec![ad(CallHost, 0, 0), halt()]);
    module.host_imports.push("bad_yield".to_owned());
    let mut vm = Vm::new(&module);
    vm.bind_hosts(&host).unwrap();
    assert_eq!(vm.run(0), VmStatus::TrapOob);
}
