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

#[test]
#[ignore]
fn measure_fuel_weights() {
    use lunaria_vm::{FMT_KIND_I64, FmtSpec, HostCall, HostRegistry};

    fn median_ns(iters: u64, mut f: impl FnMut()) -> f64 {
        let mut samples = Vec::with_capacity(5);
        for _ in 0..5 {
            let t0 = Instant::now();
            f();
            samples.push(t0.elapsed().as_nanos() as f64 / iters as f64);
        }
        samples.sort_by(|a, b| a.total_cmp(b));
        samples[2]
    }

    let make_vm = |module: &Module| {
        let mut vm = Vm::new(module);
        vm.set_fuel(u64::MAX);
        vm
    };

    // 1. Simple ALU + branch baseline (2 ops/iter * 1_000_000 = 2_000_000 ops)
    let alu_mod = Module::new(
        vec![FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 4,
        }],
        vec![1_000_000],
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 0),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 1),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    );
    let alu_ns = median_ns(2_000_000, || {
        let mut vm = make_vm(&alu_mod);
        assert_eq!(vm.run(0), VmStatus::Ok);
    });

    // 2. OP_CALL + OP_RET (200_000 calls)
    let call_mod = Module::new(
        vec![
            FunctionMeta {
                entry_pc: 0,
                num_params: 0,
                max_stack_size: 8,
            },
            FunctionMeta {
                entry_pc: 6,
                num_params: 0,
                max_stack_size: 2,
            },
        ],
        vec![200_000],
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 0),
            Instruction::abc(Opcode::Call, 2, 1, 2),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 2),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
            Instruction::abc(Opcode::Ret, 0, 0, 0),
        ],
    );
    let call_ns = median_ns(200_000, || {
        let mut vm = make_vm(&call_mod);
        assert_eq!(vm.run(0), VmStatus::Ok);
    });

    // 3. OP_ARC_ALLOC (+ OP_RC_DEC) (100_000 iters)
    let arc_mod = Module::new(
        vec![FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 4,
        }],
        vec![100_000],
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 0),
            Instruction::ad(Opcode::ArcAlloc, 2, 32),
            Instruction::abc(Opcode::RcDec, 2, 0, 0),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 3),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    );
    let arc_ns = median_ns(100_000, || {
        let mut vm = make_vm(&arc_mod);
        assert_eq!(vm.run(0), VmStatus::Ok);
    });

    // 4a. OP_MAP_NEW (50_000 iters)
    let map_new_mod = Module::new(
        vec![FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 4,
        }],
        vec![50_000],
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 0),
            Instruction::abc(Opcode::MapNew, 2, 1, 0),
            Instruction::abc(Opcode::RcDec, 2, 0, 0),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 3),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    );
    let map_new_ns = median_ns(50_000, || {
        let mut vm = make_vm(&map_new_mod);
        assert_eq!(vm.run(0), VmStatus::Ok);
    });

    // 4b. OP_MAP_INSERT (50_000 iters)
    let map_ins_mod = Module::new(
        vec![FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 5,
        }],
        vec![50_000],
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 0),
            Instruction::abc(Opcode::MapNew, 2, 1, 0),
            Instruction::abc(Opcode::MapInsert, 2, 0, 0),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 2),
            Instruction::abc(Opcode::RcDec, 2, 0, 0),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    );
    let map_ins_ns = median_ns(50_000, || {
        let mut vm = make_vm(&map_ins_mod);
        assert_eq!(vm.run(0), VmStatus::Ok);
    });

    // 4c. OP_MAP_GET (200_000 lookups on 1024-entry map)
    let map_get_mod = Module::new(
        vec![FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 8,
        }],
        vec![1024, 200_000, 1023],
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 0),
            Instruction::abc(Opcode::MapNew, 2, 1, 0),
            Instruction::abc(Opcode::MapInsert, 2, 0, 0),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 2),
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 1),
            Instruction::ad(Opcode::LoadConst, 3, 2),
            Instruction::abc(Opcode::BitAnd, 4, 0, 3),
            Instruction::abc(Opcode::MapGet, 5, 2, 4),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 3),
            Instruction::abc(Opcode::RcDec, 2, 0, 0),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    );
    let map_get_ns = median_ns(200_000, || {
        let mut vm = make_vm(&map_get_mod);
        assert_eq!(vm.run(0), VmStatus::Ok);
    });

    // 5a. OP_STR_CONCAT (50_000 heap >14B concats)
    let s1 = b"hello_lunaria_";
    let s2 = b"world_12345678";
    let mut consts = vec![50_000u64, s1.len() as u64];
    for ch in s1.chunks(8) {
        let mut w = [0u8; 8];
        w[..ch.len()].copy_from_slice(ch);
        consts.push(u64::from_le_bytes(w));
    }
    let s2_idx = consts.len() as u16;
    consts.push(s2.len() as u64);
    for ch in s2.chunks(8) {
        let mut w = [0u8; 8];
        w[..ch.len()].copy_from_slice(ch);
        consts.push(u64::from_le_bytes(w));
    }
    let str_cat_mod = Module::new(
        vec![FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 10,
        }],
        consts.clone(),
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 0),
            Instruction::ad(Opcode::LoadStr, 2, 1),
            Instruction::ad(Opcode::LoadStr, 4, s2_idx),
            Instruction::abc(Opcode::StrConcat, 6, 2, 4),
            Instruction::abc(Opcode::StrRelease, 6, 0, 0),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 3),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    );
    let str_cat_ns = median_ns(50_000, || {
        let mut vm = make_vm(&str_cat_mod);
        assert_eq!(vm.run(0), VmStatus::Ok);
    });

    // 5b. OP_STR_SLICE (100_000 slices)
    let str_slice_mod = Module::new(
        vec![FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 10,
        }],
        vec![100_000, s1.len() as u64, consts[2], consts[3]],
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 0),
            Instruction::ad(Opcode::LoadStr, 2, 1),
            Instruction::ad_signed(Opcode::LoadImm, 4, 2),
            Instruction::ad_signed(Opcode::LoadImm, 5, 10),
            Instruction::abc(Opcode::StrSlice, 6, 2, 4),
            Instruction::abc(Opcode::StrRelease, 6, 0, 0),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 3),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    );
    let str_slice_ns = median_ns(100_000, || {
        let mut vm = make_vm(&str_slice_mod);
        assert_eq!(vm.run(0), VmStatus::Ok);
    });

    // 5c. OP_FMT_NEW + OP_FMT_PUSH + OP_FMT_FINISH (50_000)
    let fmt_mod = Module::new(
        vec![FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 8,
        }],
        vec![50_000],
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 0),
            Instruction::abc(Opcode::FmtNew, 2, 0, 0),
            Instruction::abc(Opcode::FmtPush, 2, 0, FMT_KIND_I64),
            Instruction(FmtSpec::default().pack()),
            Instruction::abc(Opcode::FmtFinish, 4, 2, 0),
            Instruction::abc(Opcode::StrRelease, 4, 0, 0),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 6),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    );
    let fmt_ns = median_ns(50_000, || {
        let mut vm = make_vm(&fmt_mod);
        assert_eq!(vm.run(0), VmStatus::Ok);
    });

    // 6. OP_CALL_HOST (200_000 calls)
    let host_mod = Module::new(
        vec![FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 6,
        }],
        vec![200_000],
        vec![
            Instruction::ad_signed(Opcode::LoadImm, 0, 0),
            Instruction::ad(Opcode::LoadConst, 1, 0),
            Instruction::ad(Opcode::CallHost, 2, 0),
            Instruction::abc(Opcode::AddI64Imm, 0, 0, 1),
            Instruction::abc(Opcode::LoopIfLtI64, 0, 1, 2),
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    )
    .with_host_imports(vec!["bench.noop".to_owned()]);
    let mut reg = HostRegistry::new();
    reg.register("bench.noop", |c: &mut HostCall| c.ret_i64(0));
    let host_ns = median_ns(200_000, || {
        let mut vm = make_vm(&host_mod);
        vm.bind_hosts(&reg).unwrap();
        assert_eq!(vm.run(0), VmStatus::Ok);
    });

    let norm = |ns: f64| ((ns / alu_ns).round() as u64).max(1);
    eprintln!("=== MEASURED FUEL WEIGHTS (release, median ns/op) ===");
    eprintln!("ALU/branch baseline : {alu_ns:6.2} ns/op -> weight 1");
    eprintln!("OP_CALL + OP_RET    : {call_ns:6.2} ns/op -> weight {}", norm(call_ns));
    eprintln!("OP_ARC_ALLOC        : {arc_ns:6.2} ns/op -> weight {}", norm(arc_ns));
    eprintln!("OP_MAP_NEW          : {map_new_ns:6.2} ns/op -> weight {}", norm(map_new_ns));
    eprintln!("OP_MAP_INSERT       : {map_ins_ns:6.2} ns/op -> weight {}", norm(map_ins_ns));
    eprintln!("OP_MAP_GET          : {map_get_ns:6.2} ns/op -> weight {}", norm(map_get_ns));
    eprintln!("OP_STR_CONCAT       : {str_cat_ns:6.2} ns/op -> weight {}", norm(str_cat_ns));
    eprintln!("OP_STR_SLICE        : {str_slice_ns:6.2} ns/op -> weight {}", norm(str_slice_ns));
    eprintln!("OP_FMT_FINISH       : {fmt_ns:6.2} ns/op -> weight {}", norm(fmt_ns));
    eprintln!("OP_CALL_HOST        : {host_ns:6.2} ns/op -> weight {}", norm(host_ns));
}
