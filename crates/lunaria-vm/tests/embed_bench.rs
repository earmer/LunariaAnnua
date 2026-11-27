//! In-process embedding latency microbenchmark (`Module::decode` + `Vm::new` + `vm.run`).

use std::time::Instant;

use lunaria_vm::{
    FunctionMeta, Instruction, Module, Opcode, Vm, VmStatus,
    arc::{ArcMap, hash_u64},
};

#[test]
fn in_process_embedding_latency() {
    let module = Module::new(
        vec![FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 4,
        }],
        vec![],
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 42),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    );
    let lbc = module.encode();

    // Warm up
    for _ in 0..10 {
        let m = Module::decode(&lbc).unwrap();
        let mut vm = Vm::new(&m);
        assert_eq!(vm.run(0), VmStatus::Ok);
        assert_eq!(vm.reg(0), Some(42));
    }

    let iters = 200;
    let t0 = Instant::now();
    for _ in 0..iters {
        let m = Module::decode(&lbc).unwrap();
        let mut vm = Vm::new(&m);
        assert_eq!(vm.run(0), VmStatus::Ok);
    }
    let cold_us = t0.elapsed().as_secs_f64() * 1e6 / (iters as f64);

    let mut vm = Vm::new(&module);
    let t1 = Instant::now();
    for _ in 0..10_000 {
        assert_eq!(vm.run(0), VmStatus::Ok);
    }
    let warm_us = t1.elapsed().as_secs_f64() * 1e6 / 10_000.0;

    eprintln!(
        "[embed_bench] cold (decode + Vm::new + run): {cold_us:.2} us | warm (vm.run): {warm_us:.3} us"
    );
}

#[test]
fn arc_map_open_addressing_o1_lookup() {
    let mut vm =
        Vm::new(&Module::new(vec![], vec![], vec![Instruction::abc(Opcode::Halt, 0, 0, 0)]));
    let heap = vm.arc_heap_mut();
    let map_hdr = heap.alloc_map(0, 1);
    let map = map_hdr.cast::<ArcMap>();
    for k in 0..1000_u64 {
        let v = k * 7 + 3;
        unsafe { heap.map_insert_u64(map, k, &v).unwrap() };
    }
    let m = unsafe { &*map };
    assert_eq!(m.len, 1000);
    // Verify O(1) lookup for a sample key
    let target = 777_u64;
    let h = hash_u64(target);
    let mut idx = (h as usize) & (m.cap_mask as usize);
    let found = loop {
        let c = unsafe { *m.ctrl.add(idx) };
        assert_ne!(c, 0);
        let slot = unsafe { m.entries.add(idx * (m.entry_stride as usize)) };
        if unsafe { *slot } == target {
            break unsafe { *slot.add(1) };
        }
        idx = (idx + 1) & (m.cap_mask as usize);
    };
    assert_eq!(found, 777 * 7 + 3);
}
