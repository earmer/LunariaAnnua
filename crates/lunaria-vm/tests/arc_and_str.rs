//! ARC heap and `LunaStr` lifecycle tests.

mod common;

use common::{abc, halt, imm, run_code};
use lunaria_vm::Opcode::*;
use lunaria_vm::{ArcHeap, Instruction, LunaStr, Module, Vm, VmConfig, VmStatus};

#[test]
fn luna_str_empty_is_zero_alloc_and_short_allocates_heap() {
    let mut heap = ArcHeap::new();
    let empty = LunaStr::from_str("", &mut heap);
    assert_eq!(empty.len(), 0);
    assert!(empty.is_empty());
    assert!(empty.heap_ptr().is_none());
    assert_eq!(heap.live_count(), 0);
    assert_eq!(empty.as_str(&heap), Some(""));

    let short = LunaStr::from_str("hello lunaria!", &mut heap);
    assert_eq!(short.len(), 14);
    assert!(short.heap_ptr().is_some());
    assert_eq!(heap.live_count(), 1);
    assert_eq!(short.as_str(&heap), Some("hello lunaria!"));
    short.release(&mut heap);
    assert_eq!(heap.live_count(), 0);
}

#[test]
fn luna_str_heap_retain_release_reaches_zero_live_count() {
    let mut heap = ArcHeap::new();
    let long = LunaStr::from_str("this string exceeds fourteen bytes", &mut heap);
    assert!(long.heap_ptr().is_some());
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
fn bounded_memory_arc_loop_ten_thousand_iters() {
    // Allocate and release an array, map, and 32-byte ARC struct 10,000 times in a loop.
    let vm = run_code(
        vec![
            imm(0, 0),     // 0: i = 0
            imm(1, 10000), // 1: limit = 10_000
            imm(2, 32),    // 2: struct byte size
            imm(7, 1),     // 3: step = 1
            abc(CmpLtI64, 6, 0, 1),
            Instruction::ad_signed(JmpIfNot, 6, 11),
            abc(ArrayNew, 3, 1, 0),
            abc(ArrayPush, 3, 0, 1),
            abc(Release, 3, 0, 0),
            abc(MapNew, 4, 1, 0),
            abc(MapInsert, 4, 0, 0),
            abc(Release, 4, 0, 0),
            abc(ArcAlloc, 5, 2, 0),
            abc(Release, 5, 0, 0),
            abc(AddI64, 0, 0, 7),
            Instruction::e(JmpBack, -11),
            halt(),
        ],
        VmStatus::Ok,
    );
    assert_eq!(vm.reg(0), Some(10_000));
    assert_eq!(vm.arc_live_count(), 0);
}
