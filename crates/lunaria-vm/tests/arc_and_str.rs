//! ARC heap, `LunaStr` SSO/heap, weak references, frame arena, and format-builder lifecycle tests.

mod common;

use common::{abc, ad, halt, imm, run_code};
use lunaria_vm::Opcode::*;
use lunaria_vm::{
    ArcHeap, FMT_BASE_HEX_LOWER, FMT_KIND_F64, FMT_KIND_I64, FmtSpec, Instruction, LunaStr, Module,
    Vm, VmConfig, VmStatus,
};

#[test]
fn luna_str_sso_stays_inline_with_zero_heap_allocs() {
    let mut heap = ArcHeap::new();
    let short = LunaStr::from_str("hello lunaria!", &mut heap);
    assert_eq!(short.len(), 14);
    assert!(short.is_inline());
    assert!(!short.is_heap());
    assert_eq!(heap.live_count(), 0);
    assert_eq!(short.as_str(&heap), Some("hello lunaria!"));
}

#[test]
fn luna_str_heap_retain_release_reaches_zero_live_count() {
    let mut heap = ArcHeap::new();
    let long = LunaStr::from_str("this string exceeds fourteen bytes", &mut heap);
    assert!(long.is_heap());
    assert_eq!(heap.live_count(), 1);
    assert_eq!(long.as_str(&heap), Some("this string exceeds fourteen bytes"));

    long.retain(&mut heap);
    assert_eq!(heap.ref_count(long.heap_ptr().unwrap()), Some(2));
    long.release(&mut heap);
    assert_eq!(heap.ref_count(long.heap_ptr().unwrap()), Some(1));
    long.release(&mut heap);
    assert_eq!(heap.live_count(), 0);
}

#[test]
fn nested_arc_container_drop_reaches_zero_live_count() {
    let mut heap = ArcHeap::new();
    let outer = heap.alloc_array(1);
    unsafe { heap.set_drop_mask(outer, 1) }; // slot 0 holds child ARC handle
    for _ in 0..8 {
        let inner = heap.alloc_array(1);
        let raw = inner as usize as u64;
        unsafe { heap.array_push(outer.cast(), &raw, 1).unwrap() };
    }
    assert_eq!(heap.live_count(), 9);
    heap.rc_dec(outer);
    assert_eq!(heap.live_count(), 0);
}

#[test]
fn arc_and_weak_upgrade_opcodes_clear_after_last_release() {
    let vm = run_code(
        vec![
            imm(1, 32),
            abc(ArcAlloc, 0, 1, 0),
            abc(WeakNew, 2, 0, 0),
            abc(WeakUpgrade, 3, 2, 0),
            abc(Release, 3, 0, 0),
            abc(Release, 0, 0, 0),
            abc(WeakUpgrade, 4, 2, 0),
            halt(),
        ],
        VmStatus::Ok,
    );
    assert_ne!(vm.reg(0), Some(0));
    assert_ne!(vm.reg(2), Some(0));
    assert_eq!(vm.reg(3), vm.reg(0));
    assert_eq!(vm.reg(4), Some(0));
    assert_eq!(vm.arc_heap().live_count(), 0);
}

#[test]
fn arc_max_heap_bytes_traps_oom() {
    let module = Module::new(vec![], vec![], vec![imm(1, 256), abc(ArcAlloc, 0, 1, 0), halt()]);
    let mut vm = Vm::with_config(
        &module,
        VmConfig {
            max_heap_bytes: 128,
            ..VmConfig::default()
        },
    );
    assert_eq!(vm.run(0), VmStatus::TrapOom);
    assert_eq!(vm.arc_live_count(), 0);
}

#[test]
fn arena_alloc_returns_aligned_pointer() {
    let ok_mod = Module::new(vec![], vec![], vec![imm(1, 32), abc(ArenaAlloc, 0, 1, 4), halt()]);
    let cfg = VmConfig {
        arena_capacity: 64,
        arena_max_bytes: 64,
        ..VmConfig::default()
    };
    let mut ok_vm = Vm::with_config(&ok_mod, cfg);
    assert_eq!(ok_vm.run(0), VmStatus::Ok);
    let ptr = ok_vm.reg(0).unwrap();
    assert_ne!(ptr, 0);
    assert_eq!(ptr % 16, 0);
}

#[test]
fn arena_alloc_exceeding_max_bytes_traps_oom() {
    let oom_mod = Module::new(
        vec![],
        vec![],
        vec![imm(1, 32), abc(ArenaAlloc, 0, 1, 4), imm(2, 128), abc(ArenaAlloc, 3, 2, 3), halt()],
    );
    let cfg = VmConfig {
        arena_capacity: 64,
        arena_max_bytes: 64,
        ..VmConfig::default()
    };
    let mut oom_vm = Vm::with_config(&oom_mod, cfg);
    assert_eq!(oom_vm.run(0), VmStatus::TrapOom);
    assert_eq!(oom_vm.reg(0), Some(0));
}

#[test]
fn vm_arena_multi_slab_chaining_and_reset() {
    // Allocate 32 KiB three times (> 64 KiB initial slab) -> chains a second slab cleanly.
    let mut vm = Vm::new(&Module::new(
        vec![],
        vec![],
        vec![
            imm(1, 16384),
            abc(AddI64, 1, 1, 1), // r1 = 32768
            abc(ArenaAlloc, 2, 1, 4),
            abc(ArenaAlloc, 3, 1, 4),
            abc(ArenaAlloc, 4, 1, 4),
            halt(),
        ],
    ));
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert!(vm.frame_arena().total_bytes() > 64 * 1024);
    vm.frame_arena_mut().reset();
    assert_eq!(vm.frame_arena().used(), 0);
}

#[test]
fn bounded_memory_arc_loop_ten_thousand_iters() {
    // Allocate and release an array, map, and 32-byte ARC struct 10,000 times in a loop.
    let vm = run_code(
        vec![
            imm(0, 0),     // i = 0
            imm(1, 10000), // limit = 10_000
            imm(2, 32),    // struct byte size
            abc(ArrayNew, 3, 1, 0),
            abc(ArrayPush, 3, 0, 1),
            abc(Release, 3, 0, 0),
            abc(MapNew, 4, 1, 0),
            abc(MapInsert, 4, 0, 0),
            abc(Release, 4, 0, 0),
            abc(ArcAlloc, 5, 2, 0),
            abc(Release, 5, 0, 0),
            abc(AddI64Imm, 0, 0, 1),
            abc(LoopIfLtI64, 0, 1, 9),
            halt(),
        ],
        VmStatus::Ok,
    );
    assert_eq!(vm.reg(0), Some(10_000));
    assert_eq!(vm.arc_live_count(), 0);
}

#[test]
fn fmt_builder_produces_exact_formatted_bytes() {
    let spec_hex = FmtSpec {
        width: 6,
        base: FMT_BASE_HEX_LOWER,
        zero_pad: true,
        alternate: true,
        ..FmtSpec::default()
    }
    .pack();
    let spec_f64 = FmtSpec {
        precision: 2,
        ..FmtSpec::default()
    }
    .pack();
    let spec_plain = FmtSpec::default().pack();

    let check_mod = Module::new(
        vec![],
        vec![std::f64::consts::PI.to_bits()],
        vec![
            imm(0, 9999),
            imm(2, 255),
            ad(LoadConst, 3, 0),
            abc(FmtNew, 4, 0, 0),
            abc(FmtPush, 4, 2, FMT_KIND_I64),
            Instruction(spec_hex),
            abc(FmtPush, 4, 3, FMT_KIND_F64),
            Instruction(spec_f64),
            abc(FmtPush, 4, 0, FMT_KIND_I64),
            Instruction(spec_plain),
            abc(FmtPush, 4, 2, FMT_KIND_I64),
            Instruction(spec_hex),
            abc(FmtFinish, 6, 4, 0),
            abc(StrLen, 8, 6, 0),
            halt(),
        ],
    );
    let mut check_vm = Vm::new(&check_mod);
    assert_eq!(check_vm.run(0), VmStatus::Ok);
    let formatted = LunaStr::from_slots(&[check_vm.reg(6).unwrap(), check_vm.reg(7).unwrap()]);
    assert_eq!(formatted.as_str(check_vm.arc_heap()), Some("0x00ff3.1499990x00ff"));
    assert_eq!(check_vm.reg(8), Some(20));
}

#[test]
fn str_ops_fmt_builder_10k_heap_str_arc_loop_zero_leaks() {
    let spec_hex = FmtSpec {
        width: 6,
        base: FMT_BASE_HEX_LOWER,
        zero_pad: true,
        alternate: true,
        ..FmtSpec::default()
    }
    .pack();
    let spec_f64 = FmtSpec {
        precision: 2,
        ..FmtSpec::default()
    }
    .pack();
    let spec_plain = FmtSpec::default().pack();

    let module = Module::new(
        vec![],
        vec![std::f64::consts::PI.to_bits()],
        vec![
            imm(0, 0),
            imm(1, 10000),
            imm(2, 255),
            ad(LoadConst, 3, 0),
            abc(FmtNew, 4, 0, 0),
            abc(FmtPush, 4, 2, FMT_KIND_I64),
            Instruction(spec_hex),
            abc(FmtPush, 4, 3, FMT_KIND_F64),
            Instruction(spec_f64),
            abc(FmtPush, 4, 0, FMT_KIND_I64),
            Instruction(spec_plain),
            abc(FmtPush, 4, 2, FMT_KIND_I64),
            Instruction(spec_hex),
            abc(FmtFinish, 6, 4, 0),
            abc(StrLen, 8, 6, 0),
            abc(StrRetain, 6, 0, 0),
            abc(StrRelease, 6, 0, 0),
            abc(StrRelease, 6, 0, 0),
            abc(AddI64Imm, 0, 0, 1),
            abc(LoopIfLtI64, 0, 1, 15),
            halt(),
        ],
    );
    let mut vm = Vm::new(&module);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(10_000));
    assert_eq!(vm.reg(8), Some(20));
    assert_eq!(vm.arc_live_count(), 0);
}

#[test]
fn fmt_builder_trap_mid_format_frees_in_flight_buffers() {
    let spec_plain = FmtSpec::default().pack();
    let vm = run_code(
        vec![
            imm(0, 42),
            imm(1, 0),
            abc(FmtNew, 2, 0, 0), // outer builder
            abc(FmtPush, 2, 0, FMT_KIND_I64),
            Instruction(spec_plain),
            abc(FmtNew, 3, 0, 0), // nested inner builder
            abc(FmtPush, 3, 0, FMT_KIND_I64),
            Instruction(spec_plain),
            abc(DivI64, 4, 0, 1), // traps TrapOob mid-format!
            abc(FmtFinish, 5, 3, 0),
            abc(FmtFinish, 7, 2, 0),
            halt(),
        ],
        VmStatus::TrapOob,
    );
    assert_eq!(vm.arc_heap().live_fmt_builders(), 0);
}
