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
    use super::*;

    #[test]
    fn bytecode_instruction_formats_and_lbc_roundtrip() {
        let abc = Instruction::abc(Opcode::AddI64, 3, 4, 5);
        assert_eq!(abc.opcode(), Some(Opcode::AddI64));
        assert_eq!((abc.a(), abc.b(), abc.c()), (3, 4, 5));

        let ad = Instruction::ad_signed(Opcode::LoadImm, 7, -1234);
        assert_eq!(ad.opcode(), Some(Opcode::LoadImm));
        assert_eq!((ad.a(), ad.sd()), (7, -1234));

        let e_neg = Instruction::e(Opcode::JmpBack, -42);
        assert_eq!(e_neg.opcode(), Some(Opcode::JmpBack));
        assert_eq!(e_neg.e_offset(), -42);

        let e_min = Instruction::e(Opcode::Jmp, I24_MIN);
        assert_eq!(e_min.e_offset(), I24_MIN);
        let e_max = Instruction::e(Opcode::Jmp, I24_MAX);
        assert_eq!(e_max.e_offset(), I24_MAX);

        let module = Module::new(
            vec![FunctionMeta {
                entry_pc: 0,
                num_params: 2,
                max_stack_size: 8,
            }],
            vec![0xDEAD_BEEF_CAFE_BABE, 42],
            vec![abc, ad, e_neg, Instruction::abc(Opcode::Halt, 0, 0, 0)],
        );

        let bytes = module.encode();
        assert_eq!(&bytes[0..4], b"LUNA");
        let decoded = Module::decode(&bytes).expect("valid .lbc");
        assert_eq!(decoded, module);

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
                Instruction::ad_signed(Opcode::LoadImm, 0, 0), // r0 = sum = 0
                Instruction::ad_signed(Opcode::LoadImm, 1, 1), // r1 = i = 1
                Instruction::ad_signed(Opcode::LoadImm, 2, 10), // r2 = limit = 10
                Instruction::ad_signed(Opcode::LoadImm, 3, 1), // r3 = step = 1
                // loop header (pc = 4):
                Instruction::abc(Opcode::CmpLeI64, 4, 1, 2), // r4 = (i <= 10)
                Instruction::ad_signed(Opcode::JmpIfNot, 4, 4), // if !r4 -> pc 9
                Instruction::abc(Opcode::AddI64, 0, 0, 1),   // sum += i
                Instruction::abc(Opcode::AddI64, 1, 1, 3),   // i += 1
                Instruction::e(Opcode::JmpBack, -4),         // -> pc 4
                // pc = 9: f64 test
                Instruction::ad(Opcode::LoadConst, 5, 0), // r5 = 1.5
                Instruction::ad(Opcode::LoadConst, 6, 1), // r6 = 2.5
                Instruction::abc(Opcode::AddF64, 7, 5, 6), // r7 = 4.0
                Instruction::abc(Opcode::MulF64, 8, 7, 6), // r8 = 10.0
                Instruction::abc(Opcode::Halt, 0, 0, 0),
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
        // func 0 (entry 0): main -> calls func 1 (fact(5)), then calls host_add_ten
        // func 1 (entry 4): fact(r0) -> if r0 <= 1 return 1 else return r0 * fact(r0 - 1)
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
            vec![
                FunctionMeta {
                    entry_pc: 0,
                    num_params: 0,
                    max_stack_size: 8,
                },
                FunctionMeta {
                    entry_pc: 4,
                    num_params: 1,
                    max_stack_size: 8,
                },
            ],
            vec![],
            vec![
                // main (pc 0..4):
                Instruction::ad_signed(Opcode::LoadImm, 2, 5), // arg0 at window offset 2
                Instruction::abc(Opcode::Call, 2, 1, 0),       // r0 = fact(5)
                Instruction::ad(Opcode::CallHost, 0, 0),       // r0 = host_add_ten(r0)
                Instruction::abc(Opcode::Halt, 0, 0, 0),
                // fact (pc 4..13): r0 = n
                Instruction::ad_signed(Opcode::LoadImm, 1, 1), // r1 = 1
                Instruction::abc(Opcode::CmpLeI64, 2, 0, 1),   // r2 = (n <= 1)
                Instruction::ad_signed(Opcode::JmpIfNot, 2, 2), // if !(n <= 1) -> pc 8
                Instruction::abc(Opcode::Ret, 1, 0, 0),        // return 1
                // pc = 8:
                Instruction::abc(Opcode::SubI64, 3, 0, 1), // r3 = n - 1 (arg0 at win_off 3)
                Instruction::abc(Opcode::Call, 3, 1, 4),   // r4 = fact(n - 1)
                Instruction::abc(Opcode::MulI64, 5, 0, 4), // r5 = n * r4
                Instruction::abc(Opcode::Ret, 5, 0, 0),    // return r5
            ],
        );

        let mut vm = Vm::new(&module);
        let host_id = vm.register_host_fn(host_add_ten);
        assert_eq!(host_id, 0);
        assert_eq!(vm.run(0), VmStatus::Ok);
        assert_eq!(vm.reg(0), Some(130)); // 5! + 10 = 130
    }

    #[test]
    fn fuel_trap_on_infinite_loop() {
        let module = Module::new(
            vec![],
            vec![],
            vec![Instruction::abc(Opcode::Nop, 0, 0, 0), Instruction::e(Opcode::JmpBack, -1)],
        );

        let mut vm = Vm::new(&module);
        vm.set_fuel(5);
        assert_eq!(vm.run(0), VmStatus::TrapFuel);
        assert_eq!(vm.fuel(), 0);
    }

    #[test]
    fn oob_traps_on_div_zero_and_bad_const() {
        let div_zero = Module::new(
            vec![],
            vec![],
            vec![
                Instruction::ad_signed(Opcode::LoadImm, 0, 10),
                Instruction::ad_signed(Opcode::LoadImm, 1, 0),
                Instruction::abc(Opcode::DivI64, 2, 0, 1),
                Instruction::abc(Opcode::Halt, 0, 0, 0),
            ],
        );
        let mut vm = Vm::new(&div_zero);
        assert_eq!(vm.run(0), VmStatus::TrapOob);

        let bad_const = Module::new(
            vec![],
            vec![],
            vec![
                Instruction::ad(Opcode::LoadConst, 0, 99),
                Instruction::abc(Opcode::Halt, 0, 0, 0),
            ],
        );
        let mut vm2 = Vm::new(&bad_const);
        assert_eq!(vm2.run(0), VmStatus::TrapOob);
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
        let module = Module::new(
            vec![],
            vec![],
            vec![
                Instruction::ad_signed(Opcode::LoadImm, 1, 32), // r1 = size 32
                Instruction::abc(Opcode::ArcAlloc, 0, 1, 0),    // r0 = arc obj (rc=1)
                Instruction::abc(Opcode::WeakNew, 2, 0, 0),     // r2 = weak HandleKey
                Instruction::abc(Opcode::WeakUpgrade, 3, 2, 0), // r3 = upgraded strong (rc=2)
                Instruction::abc(Opcode::RcDec, 3, 0, 0),       // rc=1
                Instruction::abc(Opcode::RcDec, 0, 0, 0),       // rc=0 -> freed!
                Instruction::abc(Opcode::WeakUpgrade, 4, 2, 0), // r4 = 0 (dead)
                Instruction::abc(Opcode::Halt, 0, 0, 0),
            ],
        );

        let mut vm = Vm::new(&module);
        assert_eq!(vm.run(0), VmStatus::Ok);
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
                Instruction::ad_signed(Opcode::LoadImm, 1, 32), // size = 32
                Instruction::abc(Opcode::ArenaAlloc, 0, 1, 4),  // align = 1 << 4 = 16
                Instruction::ad_signed(Opcode::LoadImm, 2, 128), // size = 128 (exceeds 64B arena)
                Instruction::abc(Opcode::ArenaAlloc, 3, 2, 3),  // -> TRAP_OOM
                Instruction::abc(Opcode::Halt, 0, 0, 0),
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
        let module = Module::new(
            vec![],
            vec![],
            vec![
                Instruction::ad_signed(Opcode::LoadImm, 0, 111),
                Instruction::ad_signed(Opcode::LoadImm, 1, 222),
                Instruction::abc(Opcode::CtxPush, 0, 0, 0),
                Instruction::abc(Opcode::CtxPush, 1, 0, 0),
                Instruction::abc(Opcode::CtxPop, 2, 0, 0),
                Instruction::abc(Opcode::CtxPop, 3, 0, 0),
                Instruction::abc(Opcode::Halt, 0, 0, 0),
            ],
        );

        let mut vm = Vm::new(&module);
        assert_eq!(vm.run(0), VmStatus::Ok);
        assert_eq!(vm.reg(2), Some(222));
        assert_eq!(vm.reg(3), Some(111));
    }

    #[test]
    fn stackless_coroutine_yield_and_resume() {
        let module = Module::new(
            vec![],
            vec![],
            vec![
                Instruction::ad_signed(Opcode::LoadImm, 0, 10),
                Instruction::abc(Opcode::Yield, 0, 1, 0), // yield 10, resume into r1
                Instruction::abc(Opcode::AddI64, 0, 0, 1), // r0 = 10 + r1
                Instruction::abc(Opcode::Yield, 0, 2, 0), // yield r0, resume into r2
                Instruction::abc(Opcode::AddI64, 0, 0, 2), // r0 = r0 + r2
                Instruction::abc(Opcode::Halt, 0, 0, 0),
            ],
        );

        let mut vm = Vm::new(&module);
        assert_eq!(vm.run(0), VmStatus::Yielded);
        assert_eq!(vm.yield_value(), 10);

        assert_eq!(vm.resume(Some(5)), VmStatus::Yielded);
        assert_eq!(vm.yield_value(), 15);

        assert_eq!(vm.resume(Some(27)), VmStatus::Ok);
        assert_eq!(vm.reg(0), Some(42));
    }
}
