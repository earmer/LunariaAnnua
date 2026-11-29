//! 32-bit register VM and C99 `musttail` dispatch kernel for Lunaria.
//!
//! See `SPECIFICATION.md` §§2, 3.3–3.4, and §5.

pub mod arc;
pub mod bytecode;
pub mod context;
pub mod fmt;
pub mod host;
pub mod vm;

pub use arc::{ArcHeap, ArcObject, LunaStr, SSO_MAX_LEN};
pub use bytecode::{
    DebugInfo, DecodeError, FunctionMeta, I24_MAX, I24_MIN, Instruction, LBC_FLAG_HAS_DEBUG_INFO,
    LBC_FLAG_HAS_HOST_IMPORTS, LBC_MAGIC, LBC_VERSION, LineEntry, Module, Opcode,
};
pub use context::{
    CallFrame, FuncEntry, HostFn, MAX_CALL_DEPTH, STATUS_OK, STATUS_TRAP_FUEL, STATUS_TRAP_OOB,
    STATUS_TRAP_OOM, STATUS_YIELDED, VmContext, VmStatus,
};
pub use fmt::{
    FMT_ALIGN_CENTER, FMT_ALIGN_DEFAULT, FMT_ALIGN_LEFT, FMT_ALIGN_RIGHT, FMT_BASE_BIN,
    FMT_BASE_DEC, FMT_BASE_HEX_LOWER, FMT_BASE_HEX_UPPER, FMT_BASE_OCT, FMT_KIND_BOOL,
    FMT_KIND_F64, FMT_KIND_I64, FMT_KIND_STR, FMT_KIND_U64, FMT_NO_PRECISION, FmtSpec,
};
pub use host::{HostCall, HostClosure, HostEntry, HostRegistry};
pub use vm::{
    DEFAULT_CTX_CAP, DEFAULT_FUEL, DEFAULT_REGS_CAP, StackFrame, StackTrace, Vm, VmConfig,
    host_read_reg, host_write_reg,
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
        vm.set_fuel(0);
        assert_eq!(vm.run(0), VmStatus::TrapFuel);
        assert_eq!(vm.fuel(), 0);
        vm.set_fuel(2);
        assert_eq!(vm.run(0), VmStatus::Ok);
        assert_eq!(vm.fuel(), 1);

        run_code(vec![abc(LoopIfLtI64Const, 0, 0, 0), halt()], VmStatus::TrapOob);
    }

    #[test]
    fn mov2_handles_overlapping_registers_without_clobber() {
        let vm = run_code(vec![imm(0, 3), imm(1, 4), abc(Mov2, 1, 0, 0), halt()], VmStatus::Ok);
        assert_eq!((vm.reg(1), vm.reg(2)), (Some(3), Some(4)));
        let vm_rev = run_code(vec![imm(1, 7), imm(2, 8), abc(Mov2, 0, 1, 0), halt()], VmStatus::Ok);
        assert_eq!((vm_rev.reg(0), vm_rev.reg(1)), (Some(7), Some(8)));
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
    fn arena_alloc_and_oom_trap() {
        let ok_mod =
            Module::new(vec![], vec![], vec![imm(1, 32), abc(ArenaAlloc, 0, 1, 4), halt()]);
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

        let oom_mod = Module::new(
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
        let mut oom_vm = Vm::with_config(&oom_mod, cfg);
        assert_eq!(oom_vm.run(0), VmStatus::TrapOom);
        assert_eq!(oom_vm.reg(0), Some(0));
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

    #[test]
    fn nested_yield_and_resume_in_fast_path() {
        // main calls helper(10); helper yields 10, adds resume value, returns to main.
        let module = Module::new(
            vec![fn_meta(0, 0, 8), fn_meta(4, 1, 8)],
            vec![],
            vec![
                imm(2, 10),
                abc(Call, 2, 1, 0),
                abc(AddI64Imm, 0, 0, 5),
                halt(),
                // helper: r0 = 10
                abc(Yield, 0, 1, 0),
                abc(AddI64, 2, 0, 1),
                abc(Ret, 2, 0, 0),
            ],
        );
        let mut vm = Vm::new(&module);
        assert_eq!(vm.run(0), VmStatus::Yielded);
        assert_eq!(vm.yield_value(), 10);
        assert_eq!(vm.resume(Some(27)), VmStatus::Ok);
        assert_eq!(vm.reg(0), Some(42));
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
    fn place_pointer_copy_slots_and_imm_branch_oob() {
        // Array of 4x 1-slot i64: test ArrHdr, BoundsCheck, ArrSet1Raw/ArrGet1Raw,
        // ElemAddr, LoadOff/StoreOff, overlapping CopySlots, Retain/Release.
        let vm = run_code(
            vec![
                abc(ArrayNew, 0, 1, 0), // r0 = arr
                imm(1, 10),
                abc(ArrayPush, 0, 1, 1),
                imm(1, 20),
                abc(ArrayPush, 0, 1, 1),
                imm(1, 30),
                abc(ArrayPush, 0, 1, 1),
                abc(ArrHdr, 2, 0, 3), // r2 = data_ptr, r3 = len (3)
                imm(4, 1),
                abc(BoundsCheck, 4, 3, 0),
                abc(ArrGet1Raw, 5, 2, 4), // r5 = 20
                imm(6, 99),
                abc(ArrSet1Raw, 6, 2, 4), // arr[1] = 99
                abc(ElemAddr, 7, 0, 4),   // r7 = &arr[1]
                abc(LoadOff, 8, 7, 0),    // r8 = 99
                imm(9, 0),
                abc(ElemAddr, 10, 0, 9),  // r10 = &arr[0]
                abc(CopySlots, 7, 10, 2), // overlapping copy: arr[1..3] = arr[0..2] -> [10, 10, 99]
                imm(11, 2),
                abc(ArrGet1, 12, 0, 11), // r12 = 99
                abc(Retain, 0, 0, 0),
                abc(Release, 0, 0, 0),
                abc(Release, 0, 0, 0),
                halt(),
            ],
            VmStatus::Ok,
        );
        assert_eq!(vm.reg(5), Some(20));
        assert_eq!(vm.reg(8), Some(99));
        assert_eq!(vm.reg(12), Some(99));
        assert_eq!(vm.arc_heap().live_count(), 0);

        // JmpUnlessLtI64Imm / JmpUnlessEqImm out-of-bounds jump must trap OOB.
        run_code(vec![imm(0, 5), abc(JmpUnlessLtI64Imm, 0, 2, 50), halt()], VmStatus::TrapOob);
        run_code(vec![imm(0, 5), abc(JmpUnlessEqImm, 0, 2, 50), halt()], VmStatus::TrapOob);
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
    fn map_new_insert_find_get_rehash_and_miss() {
        // Insert 2500 keys (triggers multiple rehashes), overwrite key 42,
        // verify MapGet hit, MapFind hit, and MapGet miss.
        let vm = run_code(
            vec![
                abc(MapNew, 0, 1, 0),    // r0 = map (val_slots=1, key_kind=0)
                imm(1, 0),               // r1 = i
                imm(2, 2500),            // r2 = limit
                abc(AddI64, 3, 1, 1),    // r3 = i * 2
                abc(MapInsert, 0, 1, 3), // map[i] = i * 2
                abc(AddI64Imm, 1, 1, 1), // i += 1
                abc(LoopIfLtI64, 1, 2, 3),
                // Overwrite key 42 with 9999
                imm(4, 42),
                imm(5, 9999),
                abc(MapInsert, 0, 4, 5),
                // MapGet hit (key 42 -> r6=9999, r7=1)
                abc(MapGet, 6, 0, 4),
                // MapGet miss (key 9999 -> r8=0, r9=0)
                abc(MapGet, 8, 0, 5),
                // MapFind hit (key 42 -> r10 != u64::MAX)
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

    #[test]
    fn bounded_memory_arc_loop_ten_thousand_iters() {
        // Allocate and release an array, map, and 32-byte ARC struct 10,000 times in a loop.
        let vm = run_code(
            vec![
                imm(0, 0),     // i = 0
                imm(1, 10000), // limit = 10_000
                imm(2, 32),    // struct byte size
                // loop body (pc = 3):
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
    fn bytecode_crc32_corruption_rejected() {
        let module = Module::new(vec![], vec![42], vec![imm(0, 7), halt()]);
        let mut bytes = module.encode();
        assert_eq!(Module::decode(&bytes), Ok(module));
        // Flip a bit in the payload (not the header magic/version).
        let mid = bytes.len() - 6;
        bytes[mid] ^= 0x01;
        assert!(matches!(Module::decode(&bytes), Err(DecodeError::ChecksumMismatch { .. })));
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
    fn host_registry_bind_roundtrip_and_panic_safety() {
        let module =
            Module::new(vec![], vec![], vec![imm(0, 10), imm(1, 32), ad(CallHost, 0, 0), halt()])
                .with_host_imports(vec!["add_pair".to_owned()]);
        // Verify `.lbc` roundtrip preserves `host_imports`.
        let decoded = Module::decode(&module.encode()).expect("valid .lbc with host_imports");
        assert_eq!(decoded, module);

        let mut reg = HostRegistry::new();
        reg.register("add_pair", |call| {
            let a = call.arg_i64(0)?;
            let b = call.arg_i64(1)?;
            call.ret_i64(a + b)
        });
        let mut vm = Vm::new(&decoded);
        vm.bind_hosts(&reg).expect("bind_hosts");
        assert_eq!(vm.run(0), VmStatus::Ok);
        assert_eq!(vm.reg(0), Some(42));

        // Panicking host closure must be caught and converted to TrapOob (no unwind across C ABI).
        let mut panic_reg = HostRegistry::new();
        panic_reg.register("add_pair", |_| panic!("boom"));
        let mut vm2 = Vm::new(&decoded);
        vm2.bind_hosts(&panic_reg).expect("bind_hosts");
        assert_eq!(vm2.run(0), VmStatus::TrapOob);
    }

    #[test]
    fn str_ops_fmt_builder_and_10k_heap_str_arc_loop() {
        // Test FmtNew/FmtPush/FmtFinish with specifiers + StrLen + StrSlice + StrRelease
        // across 10,000 iterations of >14-byte heap LunaStrs -> live_count == 0.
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
                imm(0, 0),     // r0 = i
                imm(1, 10000), // r1 = limit
                imm(2, 255),   // r2 = 0xff
                ad(LoadConst, 3, 0),
                // loop (pc = 4):
                abc(FmtNew, 4, 0, 0), // r4 = buf
                abc(FmtPush, 4, 2, FMT_KIND_I64),
                Instruction(spec_hex), // "0x00ff"
                abc(FmtPush, 4, 3, FMT_KIND_F64),
                Instruction(spec_f64), // "3.14"
                abc(FmtPush, 4, 0, FMT_KIND_I64),
                Instruction(spec_plain), // i
                abc(FmtPush, 4, 2, FMT_KIND_I64),
                Instruction(spec_hex),    // "0x00ff" (>14 bytes total!)
                abc(FmtFinish, 6, 4, 0),  // r6..r7 = LunaStr
                abc(StrLen, 8, 6, 0),     // r8 = byte len
                abc(StrRetain, 6, 0, 0),  // rc = 2
                abc(StrRelease, 6, 0, 0), // rc = 1
                abc(StrRelease, 6, 0, 0), // rc = 0 -> freed!
                abc(AddI64Imm, 0, 0, 1),
                abc(LoopIfLtI64, 0, 1, 15),
                halt(),
            ],
        );
        // First verify exact formatted string bytes on a single formatting pass before the 10k loop.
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

        let mut vm = Vm::new(&module);
        assert_eq!(vm.run(0), VmStatus::Ok);
        assert_eq!(vm.reg(0), Some(10_000));
        assert_eq!(vm.reg(8), Some(20));
        assert_eq!(vm.arc_live_count(), 0);
    }

    #[test]
    fn stack_trace_debug_stripped_fuel_and_host_error() {
        use crate::bytecode::DebugInfo;

        // fn#0 (pc 0..3): calls fn#1 at pc 1, halts at pc 2
        // fn#1 (pc 3..6): calls host#0 at pc 3, divides by zero at pc 4, ret at pc 5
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

        // 1. Host callback returning Err -> multi-frame debug trace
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

        // 2. Stripped module -> fn#N (+0xXXXX) format
        let mut stripped = module.clone();
        stripped.debug = None;
        let mut vm_s = Vm::new(&stripped);
        vm_s.bind_hosts(&reg).unwrap();
        assert_eq!(vm_s.run(0), VmStatus::TrapOob);
        let rendered_s = vm_s.stack_trace().to_string();
        assert!(rendered_s.contains("at fn#1 (+0x0000)"), "{rendered_s}");
        assert!(rendered_s.contains("at fn#0 (+0x0001)"), "{rendered_s}");

        // 3. Fuel trap inside nested call -> multi-frame trace
        let mut ok_reg = HostRegistry::new();
        ok_reg.register("fail_host", |_| Ok(()));
        let mut vm_f = Vm::new(&module);
        vm_f.bind_hosts(&ok_reg).unwrap();
        vm_f.set_fuel(1); // traps on OP_CALL at pc 1
        assert_eq!(vm_f.run(0), VmStatus::TrapFuel);
        assert_eq!(vm_f.stack_trace().status, VmStatus::TrapFuel);
        assert_eq!(vm_f.stack_trace().frames[0].line, Some(9));
    }

    #[test]
    fn fmt_builder_trap_mid_format_frees_in_flight_buffers() {
        // Start outer + nested inner FmtNew, push values, then trap (div by zero) before FmtFinish.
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

    fn seal_lbc_payload(mut payload: Vec<u8>) -> Vec<u8> {
        let sum = crate::bytecode::crc32(&payload);
        payload.extend_from_slice(&sum.to_le_bytes());
        payload
    }

    fn lbc_header(flags: u16, funcs: u32, consts: u32, code: u32, extra: &[u8]) -> Vec<u8> {
        let mut p = Vec::with_capacity(20 + extra.len());
        p.extend_from_slice(&LBC_MAGIC.to_be_bytes());
        p.extend_from_slice(&LBC_VERSION.to_le_bytes());
        p.extend_from_slice(&flags.to_le_bytes());
        p.extend_from_slice(&funcs.to_le_bytes());
        p.extend_from_slice(&consts.to_le_bytes());
        p.extend_from_slice(&code.to_le_bytes());
        p.extend_from_slice(extra);
        seal_lbc_payload(p)
    }

    #[test]
    fn lbc_decoder_rejects_oom_bombs_unknown_flags_and_uleb_overflow() {
        for bytes in [
            lbc_header(0, u32::MAX, 0, 0, &[]),
            lbc_header(LBC_FLAG_HAS_HOST_IMPORTS, 0, 0, 0, &u32::MAX.to_le_bytes()),
            lbc_header(
                LBC_FLAG_HAS_DEBUG_INFO,
                0,
                0,
                0,
                &[0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F],
            ),
            // Unknown flag bit 0x0004
            lbc_header(0x0004, 0, 0, 0, &[]),
            // 5th-byte uleb32 overflow (high nibble 0x10 != 0)
            lbc_header(
                LBC_FLAG_HAS_DEBUG_INFO,
                0,
                0,
                0,
                &[0, 0, 0, 0, 0, 0, 0, 0, 0x80, 0x80, 0x80, 0x80, 0x10],
            ),
        ] {
            assert_eq!(Module::decode(&bytes), Err(DecodeError::UnexpectedEof));
        }
    }

    #[test]
    fn lbc_decoder_rejects_trailing_bytes_and_bad_indices() {
        use crate::bytecode::DebugInfo;

        let valid = Module::new(vec![], vec![], vec![halt()]).encode();
        let mut payload = valid[..valid.len() - 4].to_vec();
        payload.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        assert_eq!(Module::decode(&seal_lbc_payload(payload)), Err(DecodeError::TrailingBytes));

        let bad_fn = Module::new(vec![fn_meta(5, 0, 1)], vec![], vec![halt()]).encode();
        assert_eq!(
            Module::decode(&bad_fn),
            Err(DecodeError::InvalidFunctionEntryPc {
                fn_index: 0,
                entry_pc: 5,
                code_len: 1,
            })
        );

        let mut dbg = DebugInfo::default();
        dbg.files.push("main.luna".to_owned());
        dbg.func_names.push("main".to_owned());
        dbg.push_line(0, 3, 10);
        let bad_dbg = Module::new(vec![fn_meta(0, 0, 1)], vec![], vec![halt()])
            .with_debug(Some(dbg))
            .encode();
        assert_eq!(
            Module::decode(&bad_dbg),
            Err(DecodeError::InvalidDebugFileId {
                line_index: 0,
                file_id: 3,
                files_len: 1,
            })
        );
    }

    #[test]
    fn vm_traps_reclaim_arc_and_zero_regs_on_recursion_and_host_panic() {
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
        let mut rec_vm = Vm::new(&rec_mod);
        assert_eq!(rec_vm.run(0), VmStatus::TrapOob);
        assert_eq!(rec_vm.arc_live_count(), 0);
        assert_eq!(rec_vm.reg(1), Some(0)); // stale freed pointer zeroed
        assert_eq!(rec_vm.run(0), VmStatus::TrapOob);
        assert_eq!(rec_vm.arc_live_count(), 0);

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
        let mut pvm = Vm::new(&panic_mod);
        pvm.bind_hosts(&reg).unwrap();
        assert_eq!(pvm.run(0), VmStatus::TrapOob);
        assert_eq!(pvm.arc_live_count(), 0);
        assert_eq!(pvm.arc_heap().live_fmt_builders(), 0);
    }

    #[test]
    fn vm_str_slice_and_ctx_stack_bounds_traps() {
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

        run_code(vec![abc(CtxPop, 0, 0, 0), halt()], VmStatus::TrapOob);
        let mut push_code = vec![abc(CtxPush, 0, 0, 0); crate::vm::DEFAULT_CTX_CAP + 1];
        push_code.push(halt());
        run_code(push_code, VmStatus::TrapOom);
    }

    #[test]
    fn vm_reuse_after_yield_preserves_host_staged_str_and_reset_clears() {
        // fn0 (pc 0): yield r0 -> halt
        // fn1 (pc 2): r2 = str_len(r0..r1); str_release(r0..r1); halt
        let m = Module::new(
            vec![fn_meta(0, 0, 4), fn_meta(2, 2, 4)],
            vec![],
            vec![
                abc(Yield, 1, 0, 0),
                halt(),
                abc(StrLen, 2, 0, 0),
                abc(StrRelease, 0, 0, 0),
                halt(),
            ],
        );
        let mut vm = Vm::new(&m);
        assert_eq!(vm.run(0), VmStatus::Yielded);

        // Host abandons yielded coroutine, stages a >14B LunaStr in r0..r1, and calls fn1.
        // `run()` must NOT wipe the heap and UAF the host-staged string.
        let s = "host_staged_heap_string_over_14b";
        let [lo, hi] = LunaStr::from_str(s, vm.arc_heap_mut()).slots();
        vm.set_reg(0, lo);
        vm.set_reg(1, hi);
        assert_eq!(vm.run(2), VmStatus::Ok);
        assert_eq!(vm.reg(2), Some(s.len() as u64));
        assert_eq!(vm.arc_live_count(), 0);

        // Explicit `reset()` clears heap and zeroes registers.
        let _ = LunaStr::from_str(s, vm.arc_heap_mut());
        assert_eq!(vm.arc_live_count(), 1);
        vm.reset();
        assert_eq!(vm.arc_live_count(), 0);
        assert_eq!(vm.reg(2), Some(0));
    }

    #[test]
    fn fast_path_nested_callee_traps_sync_frames_and_preserve_func_id() {
        // fn#0 (pc 0): Call fn#1 -> Halt
        // fn#1 (pc 2): Call fn#2 -> Ret
        // fn#2 (pc 4): <trap_insn> -> Ret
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
            let funcs = vec![
                FunctionMeta {
                    entry_pc: 0,
                    num_params: 0,
                    max_stack_size: 4,
                },
                FunctionMeta {
                    entry_pc: 2,
                    num_params: 0,
                    max_stack_size: 4,
                },
                FunctionMeta {
                    entry_pc: 4,
                    num_params: 0,
                    max_stack_size: 4,
                },
            ];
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
        // ArcArray passed to LoadField / StoreField -> must trap TrapOob, never corrupt heap.
        for op in [LoadField, StoreField] {
            let vm = run_code(
                vec![abc(ArrayNew, 1, 1, 0), imm(2, 0x1234), abc(op, 2, 1, 0), halt()],
                VmStatus::TrapOob,
            );
            assert_eq!(vm.arc_live_count(), 0);
        }

        // ArcMap passed to LoadField / StoreField -> must trap TrapOob.
        for op in [LoadField, StoreField] {
            let vm = run_code(
                vec![abc(MapNew, 1, 1, 0), imm(2, 0x1234), abc(op, 2, 1, 0), halt()],
                VmStatus::TrapOob,
            );
            assert_eq!(vm.arc_live_count(), 0);
        }
    }

    #[test]
    fn arr_get1_set1_rejects_multi_slot_array() {
        for op in [ArrGet1, ArrSet1] {
            let vm = run_code(
                vec![
                    abc(ArrayNew, 0, 2, 0), // elem_width = 2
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
    fn jmp_unless_imm_zero_offset_traps_instead_of_spinning() {
        for op in [JmpUnlessLtI64Imm, JmpUnlessEqImm] {
            run_code(
                vec![
                    imm(0, 5),
                    abc(op, 0, 0, 0), // condition false (5 < 0 is false, 5 == 0 is false), off == 0
                    halt(),
                ],
                VmStatus::TrapOob,
            );
        }
    }

    #[test]
    fn fast_and_checked_path_parity_on_call_and_maps() {
        // 1. Recursive countdown of depth 20 with win_off=4, max_stack_size=4:
        //    regs_cap=520 enters fast path (520 >= 512) and seamlessly transitions to checked path
        //    once remaining regs < 512; regs_cap=128 stays in checked path. Both must return 20.
        // fn#0 (pc 0): if r0 == 0 -> ret 0; r4 = r0 - 1; r1 = call(win=4, fn#0); ret r1 + 1
        let funcs = vec![FunctionMeta {
            entry_pc: 0,
            num_params: 1,
            max_stack_size: 4,
        }];
        let code = vec![
            abc(JmpUnlessEqImm, 0, 0, 3), // if r0 != 0 goto pc 3
            imm(1, 0),
            abc(Ret, 1, 0, 0),
            abc(AddI64Imm, 4, 0, (-1_i8) as u8),
            abc(Call, 4, 0, 1),
            abc(AddI64Imm, 1, 1, 1),
            abc(Ret, 1, 0, 0),
        ];
        let module = Module::new(funcs, vec![], code);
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

        // 2. MAX_CALL_DEPTH parity: exceeding MAX_CALL_DEPTH traps TrapOob in BOTH fast and checked paths.
        for regs_cap in [4096_usize, 256] {
            let mut vm = Vm::with_config(
                &module,
                VmConfig {
                    regs_cap,
                    frames_cap: crate::context::MAX_CALL_DEPTH,
                    ..VmConfig::default()
                },
            );
            vm.set_reg(0, 300);
            assert_eq!(vm.run(0), VmStatus::TrapOob, "regs_cap={regs_cap}");
        }

        // 3. OP_MAP_INSERT multi-slot register bounds check in checked path & OP_MAP_GET width check.
        let map_oob_insert = Module::new(
            vec![],
            vec![],
            vec![
                abc(MapNew, 0, 2, 0),     // val_width = 2
                imm(1, 42),               // key
                abc(MapInsert, 0, 1, 15), // regs_cap=16 -> c=15, c+2=17 > 16 -> TrapOob
                halt(),
            ],
        );
        let mut mvm = Vm::with_config(
            &map_oob_insert,
            VmConfig {
                regs_cap: 16,
                ..VmConfig::default()
            },
        );
        assert_eq!(mvm.run(0), VmStatus::TrapOob);

        // OP_MAP_GET on val_width = 2 map -> TrapOob cleanly.
        run_code(
            vec![abc(MapNew, 0, 2, 0), imm(1, 42), abc(MapGet, 2, 0, 1), halt()],
            VmStatus::TrapOob,
        );

        // OP_MAP_FIND with str_key = 1 on u64-keyed ArcMap -> TrapOob cleanly.
        run_code(
            vec![
                abc(MapNew, 0, 1, 0), // key_kind = 0 (u64)
                abc(MapFind, 1, 0, 2),
                abc(Nop, 1, 0, 0), // str_key = 1
                halt(),
            ],
            VmStatus::TrapOob,
        );
    }
}
