#!/usr/bin/env python3
"""Generate 04b_vm_arena_alloc.lbc exercising OP_ARENA_ALLOC (2000 * 32B = 64,000B)."""
import struct
import sys
import zlib

LBC_MAGIC = 0x4C554E41
LBC_VERSION = 3

OP_HALT = 0x01
OP_LOAD_IMM = 0x03
OP_ADD_I64 = 0x05
OP_CMP_LT_I64 = 0x0E
OP_JMP_IF_NOT = 0x12
OP_JMP_BACK = 0x13
OP_RET = 0x15
OP_ARENA_ALLOC = 0x1D


def abc(op: int, a: int, b: int, c: int) -> int:
    return (op & 0xFF) | ((a & 0xFF) << 8) | ((b & 0xFF) << 16) | ((c & 0xFF) << 24)


def ad_signed(op: int, a: int, d: int) -> int:
    return (op & 0xFF) | ((a & 0xFF) << 8) | ((d & 0xFFFF) << 16)


def e_op(op: int, offset: int) -> int:
    return (op & 0xFF) | ((offset & 0xFFFFFF) << 8)


def main() -> None:
    out_path = sys.argv[1] if len(sys.argv) > 1 else "04b_vm_arena_alloc.lbc"
    # Registers:
    # r0 = i (0)
    # r1 = limit (2000)
    # r2 = step (1)
    # r3 = size (32)
    # r4 = cond
    # r5 = ptr (from OP_ARENA_ALLOC)
    # r6 = acc (count of successful allocations)
    code = [
        ad_signed(OP_LOAD_IMM, 0, 0),       # 0: r0 = 0
        ad_signed(OP_LOAD_IMM, 1, 2000),    # 1: r1 = 2000
        ad_signed(OP_LOAD_IMM, 2, 1),       # 2: r2 = 1
        ad_signed(OP_LOAD_IMM, 3, 32),      # 3: r3 = 32
        ad_signed(OP_LOAD_IMM, 6, 0),       # 4: r6 = 0
        # loop header (pc = 5):
        abc(OP_CMP_LT_I64, 4, 0, 1),        # 5: r4 = (i < 2000)
        ad_signed(OP_JMP_IF_NOT, 4, 5),     # 6: if !r4 -> pc 11
        abc(OP_ARENA_ALLOC, 5, 3, 3),       # 7: r5 = arena_alloc(size=r3, align_shift=3)
        abc(OP_ADD_I64, 6, 6, 2),           # 8: acc += 1
        abc(OP_ADD_I64, 0, 0, 2),           # 9: i += 1
        e_op(OP_JMP_BACK, -5),              # 10: -> pc 5
        abc(OP_RET, 6, 0, 0),               # 11: return acc (2000)
        abc(OP_HALT, 0, 0, 0),              # 12: halt
    ]

    functions = [(0, 0, 8)]  # entry_pc=0, num_params=0, max_stack_size=8
    constants = []

    buf = bytearray()
    buf += struct.pack(">I", LBC_MAGIC)
    buf += struct.pack("<HHIII", LBC_VERSION, 0, len(functions), len(constants), len(code))
    for entry_pc, num_params, max_stack in functions:
        buf += struct.pack("<IBB2x", entry_pc, num_params, max_stack)
    for insn in code:
        buf += struct.pack("<I", insn)
    buf += struct.pack("<I", zlib.crc32(buf) & 0xFFFFFFFF)

    with open(out_path, "wb") as f:
        f.write(buf)


if __name__ == "__main__":
    main()
