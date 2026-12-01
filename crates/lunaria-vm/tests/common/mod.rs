#![allow(dead_code)]

use lunaria_vm::bytecode::crc32;
use lunaria_vm::{FunctionMeta, Instruction, LBC_MAGIC, LBC_VERSION, Module, Opcode, Vm, VmStatus};

pub const fn abc(op: Opcode, a: u8, b: u8, c: u8) -> Instruction {
    Instruction::abc(op, a, b, c)
}

pub const fn ad(op: Opcode, a: u8, d: u16) -> Instruction {
    Instruction::ad(op, a, d)
}

pub const fn imm(a: u8, d: i16) -> Instruction {
    Instruction::ad_signed(Opcode::LoadImm, a, d)
}

pub const fn halt() -> Instruction {
    abc(Opcode::Halt, 0, 0, 0)
}

pub const fn fn_meta(entry_pc: u32, num_params: u8, max_stack_size: u8) -> FunctionMeta {
    FunctionMeta {
        entry_pc,
        num_params,
        max_stack_size,
    }
}

pub fn run_code(code: Vec<Instruction>, expected: VmStatus) -> Vm {
    let mut vm = Vm::new(&Module::new(vec![], vec![], code));
    assert_eq!(vm.run(0), expected);
    vm
}

pub fn seal_lbc_payload(mut payload: Vec<u8>) -> Vec<u8> {
    let sum = crc32(&payload);
    payload.extend_from_slice(&sum.to_le_bytes());
    payload
}

pub fn lbc_header(flags: u16, funcs: u32, consts: u32, code: u32, extra: &[u8]) -> Vec<u8> {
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
