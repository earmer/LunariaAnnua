//! 32-bit register VM and C99 `musttail` dispatch kernel for Lunaria.
//!
//! See `SPECIFICATION.md` §§2, 3.3–3.4, and §5.

pub mod arc;
pub mod bytecode;
pub mod context;
pub mod vm;

pub use arc::{ArcHeap, ArcObject, LunaStr, SSO_MAX_LEN};
pub use bytecode::{
    DecodeError, FunctionMeta, I24_MAX, I24_MIN, Instruction, LBC_MAGIC, LBC_VERSION, Module,
    Opcode,
};
pub use context::{
    CallFrame, FuncEntry, HostFn, MAX_CALL_DEPTH, STATUS_OK, STATUS_TRAP_FUEL, STATUS_TRAP_OOB,
    STATUS_TRAP_OOM, STATUS_YIELDED, VmContext, VmStatus,
};
pub use vm::{
    DEFAULT_CTX_CAP, DEFAULT_FUEL, DEFAULT_REGS_CAP, Vm, VmConfig, host_read_reg, host_write_reg,
};

#[cfg(test)]
mod tests {
    use Opcode::*;

    use super::*;

    const fn abc(op: Opcode, a: u8, b: u8, c: u8) -> Instruction {
        Instruction::abc(op, a, b, c)
    }

    const fn ad(op: Opcode, a: u8, d: u16) -> Instruction {
        Instruction::ad(op, a, d)
    }

    const fn imm(a: u8, d: i16) -> Instruction {
        Instruction::ad_signed(LoadImm, a, d)
    }

    const fn halt() -> Instruction {
        abc(Halt, 0, 0, 0)
    }

    const fn fn_meta(entry_pc: u32, num_params: u8, max_stack_size: u8) -> FunctionMeta {
        FunctionMeta {
            entry_pc,
            num_params,
            max_stack_size,
        }
    }

    fn run_code(code: Vec<Instruction>, expected: VmStatus) -> Vm {
        let mut vm = Vm::new(&Module::new(vec![], vec![], code));
        assert_eq!(vm.run(0), expected);
        vm
    }

    #[test]
    fn bytecode_instruction_formats_and_lbc_roundtrip() {
        let insn_abc = abc(AddI64, 3, 4, 5);
        assert_eq!(insn_abc.opcode(), Some(AddI64));
        assert_eq!((insn_abc.a(), insn_abc.b(), insn_abc.c()), (3, 4, 5));

        let insn_ad = imm(7, -1234);
        assert_eq!(insn_ad.opcode(), Some(LoadImm));
        assert_eq!((insn_ad.a(), insn_ad.sd()), (7, -1234));

        let e_neg = Instruction::e(JmpBack, -42);
        assert_eq!(e_neg.opcode(), Some(JmpBack));
        assert_eq!(e_neg.e_offset(), -42);
        assert_eq!(Instruction::e(Jmp, I24_MIN).e_offset(), I24_MIN);
        assert_eq!(Instruction::e(Jmp, I24_MAX).e_offset(), I24_MAX);

        let module = Module::new(
            vec![fn_meta(0, 2, 8)],
            vec![0xDEAD_BEEF_CAFE_BABE, 42],
            vec![insn_abc, insn_ad, e_neg, halt()],
        );

        let bytes = module.encode();
        assert_eq!(&bytes[0..4], b"LUNA");
        assert_eq!(Module::decode(&bytes).expect("valid .lbc"), module);

        let mut bad_magic = bytes.clone();
        bad_magic[0] = b'X';
        assert!(matches!(Module::decode(&bad_magic), Err(DecodeError::InvalidMagic(_))));

        let mut bad_ver = bytes.clone();
        bad_ver[4] = 99;
        assert_eq!(Module::decode(&bad_ver), Err(DecodeError::UnsupportedVersion(99)));
        assert_eq!(Module::decode(&bytes[..10]), Err(DecodeError::UnexpectedEof));
    }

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
    fn recursive_calls_and_host_callback() {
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
    fn fuel_trap_on_infinite_loop() {
        let mut vm = Vm::new(&Module::new(
            vec![],
            vec![],
            vec![abc(Nop, 0, 0, 0), Instruction::e(JmpBack, -1)],
        ));
        vm.set_fuel(5);
        assert_eq!(vm.run(0), VmStatus::TrapFuel);
        assert_eq!(vm.fuel(), 0);
    }

    #[test]
    fn oob_traps_on_div_zero_and_bad_const() {
        run_code(vec![imm(0, 10), imm(1, 0), abc(DivI64, 2, 0, 1), halt()], VmStatus::TrapOob);
        run_code(vec![ad(LoadConst, 0, 99), halt()], VmStatus::TrapOob);
    }

    #[test]
    fn dispatch_checks_fallthrough_and_shifted_register_window() {
        run_code(vec![abc(Nop, 0, 0, 0)], VmStatus::TrapOob);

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
        vm.set_fuel(1);
        assert_eq!(vm.run(0), VmStatus::TrapFuel);
        assert_eq!(vm.fuel(), 0);
        vm.set_fuel(2);
        assert_eq!(vm.run(0), VmStatus::Ok);
        assert_eq!(vm.fuel(), 1);

        run_code(vec![abc(LoopIfLtI64Const, 0, 0, 0), halt()], VmStatus::TrapOob);
    }

    #[test]
    fn mov2_preserves_forward_copy_order_on_overlap() {
        let vm = run_code(vec![imm(0, 3), imm(1, 4), abc(Mov2, 1, 0, 0), halt()], VmStatus::Ok);
        assert_eq!((vm.reg(1), vm.reg(2)), (Some(3), Some(3)));
    }

    #[test]
    fn arc_heap_and_sso_strings() {
        let mut heap = ArcHeap::new();

        let short = LunaStr::from_str("hello lunaria!", &mut heap);
        assert_eq!(short.len(), 14);
        assert!(short.is_inline());
        assert!(!short.is_heap());
        assert_eq!(heap.live_count(), 0);
        assert_eq!(short.as_str(&heap), Some("hello lunaria!"));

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
    fn arc_and_weak_upgrade_opcodes() {
        let vm = run_code(
            vec![
                imm(1, 32),
                abc(ArcAlloc, 0, 1, 0),
                abc(WeakNew, 2, 0, 0),
                abc(WeakUpgrade, 3, 2, 0),
                abc(RcDec, 3, 0, 0),
                abc(RcDec, 0, 0, 0),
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
    fn arena_alloc_and_oom_trap() {
        let module = Module::new(
            vec![],
            vec![],
            vec![
                imm(1, 32),
                abc(ArenaAlloc, 0, 1, 4),
                imm(2, 128),
                abc(ArenaAlloc, 3, 2, 3),
                halt(),
            ],
        );
        let cfg = VmConfig {
            arena_capacity: 64,
            ..VmConfig::default()
        };
        let mut vm = Vm::with_config(&module, cfg);
        assert_eq!(vm.run(0), VmStatus::TrapOom);
        let ptr = vm.reg(0).unwrap();
        assert_ne!(ptr, 0);
        assert_eq!(ptr % 16, 0);
    }

    #[test]
    fn ctx_push_and_pop() {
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
    fn stackless_coroutine_yield_and_resume() {
        let mut vm = Vm::new(&Module::new(
            vec![],
            vec![],
            vec![
                imm(0, 10),
                abc(Yield, 0, 1, 0),
                abc(AddI64, 0, 0, 1),
                abc(Yield, 0, 2, 0),
                abc(AddI64, 0, 0, 2),
                halt(),
            ],
        ));
        assert_eq!(vm.run(0), VmStatus::Yielded);
        assert_eq!(vm.yield_value(), 10);

        assert_eq!(vm.resume(Some(5)), VmStatus::Yielded);
        assert_eq!(vm.yield_value(), 15);

        assert_eq!(vm.resume(Some(27)), VmStatus::Ok);
        assert_eq!(vm.reg(0), Some(42));
    }
}
