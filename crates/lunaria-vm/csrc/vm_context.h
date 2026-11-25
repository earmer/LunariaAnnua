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

/* Opcodes */
enum LunariaOpcode {
    OP_NOP          = 0x00,
    OP_HALT         = 0x01,
    OP_MOV          = 0x02,
    OP_LOAD_IMM     = 0x03,
    OP_LOAD_CONST   = 0x04,
    OP_ADD_I64      = 0x05,
    OP_SUB_I64      = 0x06,
    OP_MUL_I64      = 0x07,
    OP_DIV_I64      = 0x08,
    OP_ADD_F64      = 0x09,
    OP_SUB_F64      = 0x0A,
    OP_MUL_F64      = 0x0B,
    OP_DIV_F64      = 0x0C,
    OP_CMP_EQ       = 0x0D,
    OP_CMP_LT_I64   = 0x0E,
    OP_CMP_LE_I64   = 0x0F,
    OP_JMP          = 0x10,
    OP_JMP_IF       = 0x11,
    OP_JMP_IF_NOT   = 0x12,
    OP_JMP_BACK     = 0x13,
    OP_CALL         = 0x14,
    OP_RET          = 0x15,
    OP_CALL_HOST    = 0x16,
    OP_YIELD        = 0x17,
    OP_CTX_PUSH     = 0x18,
    OP_CTX_POP      = 0x19,
    OP_ARC_ALLOC    = 0x1A,
    OP_RC_INC       = 0x1B,
    OP_RC_DEC       = 0x1C,
    OP_WEAK_NEW     = 0x1D,
    OP_WEAK_UPGRADE = 0x1E,
    OP_ARENA_ALLOC  = 0x1F,
    OP_JMP_UNLESS_EQ     = 0x20,
    OP_JMP_UNLESS_LT_I64 = 0x21,
    OP_JMP_UNLESS_LE_I64 = 0x22,
    OP_ADD_I64_IMM       = 0x23,
    OP_LOOP_IF_LT_I64    = 0x24,
    OP_LOOP_IF_LE_I64    = 0x25,
    OP_LOOP_IF_LT_I64_CONST = 0x26,
    OP_MOV2                = 0x27,
    OP_REM_I64              = 0x28,
    OP_BIT_AND              = 0x29,
    OP_BIT_OR               = 0x2A,
    OP_BIT_XOR              = 0x2B,
    OP_SHL                  = 0x2C,
    OP_SHR                  = 0x2D,
    OP_LOAD_FIELD           = 0x2E,
    OP_STORE_FIELD          = 0x2F,
    OP_LOAD_ARENA_FIELD     = 0x30,
    OP_STORE_ARENA_FIELD    = 0x31,
    OP_ARRAY_NEW            = 0x32,
    OP_ARRAY_LOAD           = 0x33,
    OP_ARRAY_STORE          = 0x34,
    OP_ARRAY_LEN            = 0x35,
    OP_ARRAY_SLICE          = 0x36,
    OP_ARRAY_PUSH           = 0x37,
    OP_LOAD_STR             = 0x38,
    OP_CMP_EQ_STR           = 0x39,
    OP_CMP_EQ_F64           = 0x3A,
    OP_CMP_LT_F64           = 0x3B,
    OP_CMP_LE_F64           = 0x3C,
    OP_MAP_FIND             = 0x3D,
    OP_REM_U64              = 0x3E,
    OP_SHR_U64              = 0x3F,
    OP_DIV_U64              = 0x40,
    OP_CMP_LT_U64           = 0x41,
    OP_CMP_LE_U64           = 0x42,
    OP_COUNT                = 0x43
};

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
uint8_t *lunaria_rt_field(VmContext *ctx, uint64_t obj_ptr, uint8_t slot);
uint8_t *lunaria_rt_arena_field(VmContext *ctx, uint64_t obj_ptr, uint8_t slot);
typedef struct ArrayBuffer {
    uint64_t *slots;
    uint32_t len;
    uint32_t width;
} ArrayBuffer;

uint32_t lunaria_rt_array_new(VmContext *ctx, uint8_t width, uint64_t *out_ptr);
uint32_t lunaria_rt_array_buffer(VmContext *ctx, uint64_t obj, ArrayBuffer *out);
uint32_t lunaria_rt_array_push(VmContext *ctx, uint64_t obj, const uint64_t *slots, uint8_t width);
uint32_t lunaria_rt_load_str(VmContext *ctx, uint16_t constant, uint64_t *dst);
uint32_t lunaria_rt_str_eq(VmContext *ctx, const uint64_t *lhs, const uint64_t *rhs);
void     lunaria_rt_rc_inc(VmContext *ctx, uint64_t obj_ptr);
void     lunaria_rt_rc_dec(VmContext *ctx, uint64_t obj_ptr);
uint32_t lunaria_rt_weak_new(VmContext *ctx, uint64_t obj_ptr, uint64_t *out_key);
uint64_t lunaria_rt_weak_upgrade(VmContext *ctx, uint64_t raw_key);
uint32_t lunaria_rt_arena_alloc(VmContext *ctx, uint64_t size, uint64_t align_shift, uint64_t *out_ptr);

#ifdef __cplusplus
}
#endif

#endif /* LUNARIA_VM_CONTEXT_H */
