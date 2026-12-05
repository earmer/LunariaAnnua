//! VM opcode execution tests: arithmetic, control flow, calls, host callbacks,
//! coroutines, place pointers, maps, and context stack.

mod common;

use common::{abc, ad, fn_meta, halt, imm, run_code};
use lunaria_vm::Opcode::*;
use lunaria_vm::{
    HostRegistry, Instruction, Module, STATUS_OK, STATUS_TRAP_OOB, Vm, VmContext, VmStatus,
    host_read_reg, host_write_reg,
};

#[test]
fn arithmetic_and_loop_control_flow() {
    // Compute sum(1..=10) = 55 using a JMP_BACK loop, then verify f64 ops.
    let module = Module::new(
        vec![],
        vec![1.5_f64.to_bits(), 2.5_f64.to_bits()],
        vec![
            imm(0, 0),
            imm(1, 1),
            imm(2, 10),
            imm(3, 1),
            abc(CmpLeI64, 4, 1, 2),
            Instruction::ad_signed(JmpIfNot, 4, 4),
            abc(AddI64, 0, 0, 1),
            abc(AddI64, 1, 1, 3),
            Instruction::e(JmpBack, -4),
            ad(LoadConst, 5, 0),
            ad(LoadConst, 6, 1),
            abc(AddF64, 7, 5, 6),
            abc(MulF64, 8, 7, 6),
            halt(),
        ],
    );

    let mut vm = Vm::new(&module);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(55));
    assert_eq!(f64::from_bits(vm.reg(7).unwrap()), 4.0);
    assert_eq!(f64::from_bits(vm.reg(8).unwrap()), 10.0);
}

#[test]
fn recursive_calls_and_c_host_callback() {
    unsafe extern "C" fn host_add_ten(ctx: *mut VmContext, base_offset: u32) -> u32 {
        // SAFETY: `ctx` is valid during host callback.
        let Ok(v) = (unsafe { host_read_reg(ctx, base_offset) }) else {
            return STATUS_TRAP_OOB;
        };
        // SAFETY: `ctx` is valid during host callback.
        match unsafe { host_write_reg(ctx, base_offset, v + 10) } {
            Ok(()) => STATUS_OK,
            Err(code) => code,
        }
    }

    let module = Module::new(
        vec![fn_meta(0, 0, 8), fn_meta(4, 1, 8)],
        vec![],
        vec![
            imm(2, 5),
            abc(Call, 2, 1, 0),
            ad(CallHost, 0, 0),
            halt(),
            imm(1, 1),
            abc(CmpLeI64, 2, 0, 1),
            Instruction::ad_signed(JmpIfNot, 2, 2),
            abc(Ret, 1, 0, 0),
            abc(SubI64, 3, 0, 1),
            abc(Call, 3, 1, 4),
            abc(MulI64, 5, 0, 4),
            abc(Ret, 5, 0, 0),
        ],
    );

    let mut vm = Vm::new(&module);
    assert_eq!(vm.register_host_fn(host_add_ten), 0);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(130)); // 5! + 10 = 130
}

#[test]
fn host_registry_bind_and_call_roundtrip() {
    let module =
        Module::new(vec![], vec![], vec![imm(0, 10), imm(1, 32), ad(CallHost, 0, 0), halt()])
            .with_host_imports(vec!["add_pair".to_owned()]);
    let mut reg = HostRegistry::new();
    reg.register("add_pair", |call| {
        let a = call.arg_i64(0)?;
        let b = call.arg_i64(1)?;
        call.ret_i64(a + b)
    });
    let mut vm = Vm::new(&module);
    vm.bind_hosts(&reg).expect("bind_hosts");
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(42));
}

#[test]
fn host_registry_catches_closure_panic_as_trap_oob() {
    let module = Module::new(vec![], vec![], vec![ad(CallHost, 0, 0), halt()])
        .with_host_imports(vec!["boom".to_owned()]);
    let mut reg = HostRegistry::new();
    reg.register("boom", |_| panic!("boom"));
    let mut vm = Vm::new(&module);
    vm.bind_hosts(&reg).expect("bind_hosts");
    assert_eq!(vm.run(0), VmStatus::TrapOob);
}

#[test]
fn mov2_handles_overlapping_registers_without_clobber() {
    let vm = run_code(vec![imm(0, 3), imm(1, 4), abc(Mov2, 1, 0, 0), halt()], VmStatus::Ok);
    assert_eq!((vm.reg(1), vm.reg(2)), (Some(3), Some(4)));
    let vm_rev = run_code(vec![imm(1, 7), imm(2, 8), abc(Mov2, 0, 1, 0), halt()], VmStatus::Ok);
    assert_eq!((vm_rev.reg(0), vm_rev.reg(1)), (Some(7), Some(8)));
}

#[test]
fn ctx_push_and_pop_lifo_order() {
    let vm = run_code(
        vec![
            imm(0, 111),
            imm(1, 222),
            abc(CtxPush, 0, 0, 0),
            abc(CtxPush, 1, 0, 0),
            abc(CtxPop, 2, 0, 0),
            abc(CtxPop, 3, 0, 0),
            halt(),
        ],
        VmStatus::Ok,
    );
    assert_eq!(vm.reg(2), Some(222));
    assert_eq!(vm.reg(3), Some(111));
}

#[test]
fn map_new_insert_find_get_rehash_and_miss() {
    let vm = run_code(
        vec![
            abc(MapNew, 0, 1, 0),
            imm(1, 0),
            imm(2, 2500),
            imm(12, 1),
            abc(CmpLtI64, 11, 1, 2),
            Instruction::ad_signed(JmpIfNot, 11, 5),
            abc(AddI64, 3, 1, 1),
            abc(MapInsert, 0, 1, 3),
            abc(AddI64, 1, 1, 12),
            Instruction::e(JmpBack, -5),
            imm(4, 42),
            imm(5, 9999),
            abc(MapInsert, 0, 4, 5),
            abc(MapGet, 6, 0, 4),
            abc(MapGet, 8, 0, 5),
            abc(MapFind, 10, 0, 4),
            abc(Nop, 0, 0, 0), // aux word: str_key = 0
            abc(Release, 0, 0, 0),
            halt(),
        ],
        VmStatus::Ok,
    );
    assert_eq!(vm.reg(6), Some(9999));
    assert_eq!(vm.reg(7), Some(1));
    assert_eq!(vm.reg(8), Some(0));
    assert_eq!(vm.reg(9), Some(0));
    assert_ne!(vm.reg(10), Some(u64::MAX));
    assert_eq!(vm.arc_heap().live_count(), 0);
}
