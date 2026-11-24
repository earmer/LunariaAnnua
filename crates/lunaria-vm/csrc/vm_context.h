#ifndef LUNARIA_VM_CONTEXT_H
#define LUNARIA_VM_CONTEXT_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* VM execution status codes */
#define STATUS_OK         0u
#define STATUS_YIELDED    1u
#define STATUS_TRAP_FUEL  2u
#define STATUS_TRAP_OOB   3u
#define STATUS_TRAP_OOM   4u

/* Call stack depth limit (protects fallback dispatchers from native stack overflow) */
#define MAX_CALL_DEPTH    256u

/* 32-bit fixed-width instruction decoding macros (ABC / AD / E formats) */
#define LUNARIA_INSN_OP(insn) ((uint8_t)((insn) & 0xFFu))
#define LUNARIA_INSN_A(insn)  ((uint8_t)(((insn) >> 8) & 0xFFu))
#define LUNARIA_INSN_B(insn)  ((uint8_t)(((insn) >> 16) & 0xFFu))
#define LUNARIA_INSN_C(insn)  ((uint8_t)(((insn) >> 24) & 0xFFu))
#define LUNARIA_INSN_D(insn)  ((uint16_t)(((insn) >> 16) & 0xFFFFu))
#define LUNARIA_INSN_SD(insn) ((int16_t)(((insn) >> 16) & 0xFFFFu))
#define LUNARIA_INSN_E(insn)  ((int32_t)(insn) >> 8)

/* Opcode table: X(ENUM, VALUE, HANDLER) */
#define LUNARIA_OPCODES(X)                  \
    X(OP_NOP,          0x00, op_nop)          \
    X(OP_HALT,         0x01, op_halt)         \
    X(OP_MOV,          0x02, op_mov)          \
    X(OP_LOAD_IMM,     0x03, op_load_imm)     \
    X(OP_LOAD_CONST,   0x04, op_load_const)   \
    X(OP_ADD_I64,      0x05, op_add_i64)      \
    X(OP_SUB_I64,      0x06, op_sub_i64)      \
    X(OP_MUL_I64,      0x07, op_mul_i64)      \
    X(OP_DIV_I64,      0x08, op_div_i64)      \
    X(OP_ADD_F64,      0x09, op_add_f64)      \
    X(OP_SUB_F64,      0x0A, op_sub_f64)      \
    X(OP_MUL_F64,      0x0B, op_mul_f64)      \
    X(OP_DIV_F64,      0x0C, op_div_f64)      \
    X(OP_CMP_EQ,       0x0D, op_cmp_eq)       \
    X(OP_CMP_LT_I64,   0x0E, op_cmp_lt_i64)   \
    X(OP_CMP_LE_I64,   0x0F, op_cmp_le_i64)   \
    X(OP_JMP,          0x10, op_jmp)          \
    X(OP_JMP_IF,       0x11, op_jmp_if)       \
    X(OP_JMP_IF_NOT,   0x12, op_jmp_if_not)   \
    X(OP_JMP_BACK,     0x13, op_jmp_back)     \
    X(OP_CALL,         0x14, op_call)         \
    X(OP_RET,          0x15, op_ret)          \
    X(OP_CALL_HOST,    0x16, op_call_host)    \
    X(OP_YIELD,        0x17, op_yield)        \
    X(OP_CTX_PUSH,     0x18, op_ctx_push)     \
    X(OP_CTX_POP,      0x19, op_ctx_pop)      \
    X(OP_ARC_ALLOC,    0x1A, op_arc_alloc)    \
    X(OP_RC_INC,       0x1B, op_rc_inc)       \
    X(OP_RC_DEC,       0x1C, op_rc_dec)       \
    X(OP_WEAK_NEW,     0x1D, op_weak_new)     \
    X(OP_WEAK_UPGRADE, 0x1E, op_weak_upgrade) \
    X(OP_ARENA_ALLOC,  0x1F, op_arena_alloc)

#define LUNARIA_OP_ENUM(name, val, fn) name = val,
enum LunariaOpcode {
    LUNARIA_OPCODES(LUNARIA_OP_ENUM)
    OP_COUNT = 0x20
};
#undef LUNARIA_OP_ENUM

typedef struct VmContext VmContext;
typedef struct ArcHeap ArcHeap;
typedef struct FrameArena FrameArena;

typedef uint32_t (*HostFn)(VmContext *ctx, uint32_t base_offset);

typedef struct CallFrame {
    uint32_t func_id;
    uint32_t base_offset;
    uint32_t saved_pc;
    uint8_t  ret_reg;
    uint8_t  _pad[3];
} CallFrame;

typedef struct FuncEntry {
    uint32_t entry_pc;
    uint32_t max_stack_size;
} FuncEntry;

struct VmContext {
    const uint32_t  *code_base;
    uint64_t        *regs_base;
    const uint64_t  *consts_base;
    CallFrame       *frames_base;
    const HostFn    *host_fns;
    const FuncEntry *func_table;
    ArcHeap         *arc_heap;
    FrameArena      *frame_arena;
    uint64_t        *ctx_stack;
    uint64_t         yield_value;
    uint32_t         code_len;
    uint32_t         pc_idx;
    uint32_t         regs_cap;
    uint32_t         base_offset;
    uint32_t         consts_len;
    uint32_t         frames_cap;
    uint32_t         frame_count;
    int32_t          fuel;
    uint32_t         status;
    uint32_t         yield_reg;
    uint32_t         host_fns_len;
    uint32_t         func_table_len;
    uint32_t         ctx_cap;
    uint32_t         ctx_len;
};

/* Layout verification against Rust #[repr(C)] definitions */
_Static_assert(sizeof(CallFrame) == 16, "CallFrame size must be 16 bytes");
_Static_assert(offsetof(CallFrame, func_id) == 0, "CallFrame.func_id offset");
_Static_assert(offsetof(CallFrame, base_offset) == 4, "CallFrame.base_offset offset");
_Static_assert(offsetof(CallFrame, saved_pc) == 8, "CallFrame.saved_pc offset");
_Static_assert(offsetof(CallFrame, ret_reg) == 12, "CallFrame.ret_reg offset");

_Static_assert(sizeof(FuncEntry) == 8, "FuncEntry size must be 8 bytes");
_Static_assert(offsetof(FuncEntry, entry_pc) == 0, "FuncEntry.entry_pc offset");
_Static_assert(offsetof(FuncEntry, max_stack_size) == 4, "FuncEntry.max_stack_size offset");

_Static_assert(offsetof(VmContext, code_base) == 0, "VmContext.code_base offset");
_Static_assert(
    offsetof(VmContext, yield_value) == 9 * sizeof(void *),
    "VmContext.yield_value offset"
);
_Static_assert(
    offsetof(VmContext, code_len) == 9 * sizeof(void *) + 8,
    "VmContext.code_len offset"
);
_Static_assert(
    sizeof(VmContext) == 9 * sizeof(void *) + 8 + 14 * sizeof(uint32_t),
    "VmContext total size"
);

/* C99 dispatch entry point */
uint32_t lunaria_vm_run(VmContext *ctx);

/* Rust runtime helper functions called by the C99 dispatch kernel */
uint32_t lunaria_rt_arc_alloc(VmContext *ctx, uint64_t size, uint64_t *out_ptr);
void     lunaria_rt_rc_inc(VmContext *ctx, uint64_t obj_ptr);
void     lunaria_rt_rc_dec(VmContext *ctx, uint64_t obj_ptr);
uint32_t lunaria_rt_weak_new(VmContext *ctx, uint64_t obj_ptr, uint64_t *out_key);
uint64_t lunaria_rt_weak_upgrade(VmContext *ctx, uint64_t raw_key);
uint32_t lunaria_rt_arena_alloc(VmContext *ctx, uint64_t size, uint64_t align_shift, uint64_t *out_ptr);

#ifdef __cplusplus
}
#endif

#endif /* LUNARIA_VM_CONTEXT_H */
