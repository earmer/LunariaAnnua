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
#define MAX_CALL_DEPTH        256u

/* Fast-path register window guarantee: any u8 reg + u8 width (<= 510) stays in bounds */
#define FAST_PATH_REG_WINDOW  512u

/* ARC object kinds & flags */
#define ARC_KIND_BYTES    0u
#define ARC_KIND_STRUCT   1u
#define ARC_KIND_ARRAY    2u
#define ARC_KIND_MAP      3u
#define ARC_KIND_STRING   4u

#define ARC_FLAG_HAS_WEAK      1u
#define ARC_FLAG_HAS_RC_FIELDS 2u
#define ARC_FLAG_IMMORTAL      4u
#define ARC_FLAG_INLINE_DATA   8u

/* Open-addressing ArcMap constants */
#define MAP_CTRL_EMPTY        0x00u
#define MAP_CTRL_TOMBSTONE    0x01u
#define MAP_CTRL_OCCUPIED_BIT 0x80u
#define MAP_HASH_MUL          0x517cc1b727220a95ULL
#define MAP_KEY_U64           0u
#define MAP_KEY_STR           1u

/* String & drop-mask / fmt encoding constants */
#define STR_TAG_HEAP          0xFFu
#define STR_TAG_SHIFT         56u
#define DROP_MASK_NONE        0xFFFFu
#define FMT_KIND_STR          4u

/* OP_CAST conversion kinds */
enum LunariaCastKind {
    CAST_I64_TO_F64  = 0u,
    CAST_U64_TO_F64  = 1u,
    CAST_F64_TO_I64  = 2u,
    CAST_F64_TO_U64  = 3u,
    CAST_TRUNC_I32   = 4u,
    CAST_TRUNC_U8    = 5u,
    CAST_F64_TO_F32  = 6u,
    CAST_INT_TO_BOOL = 7u,
    CAST_F64_TO_BOOL = 8u
};

/* 32-bit fixed-width instruction decoding macros (ABC / AD / E formats) */
#define LUNARIA_INSN_OP(insn) ((uint8_t)((insn) & 0xFFu))
#define LUNARIA_INSN_A(insn)  ((uint8_t)(((insn) >> 8) & 0xFFu))
#define LUNARIA_INSN_B(insn)  ((uint8_t)(((insn) >> 16) & 0xFFu))
#define LUNARIA_INSN_C(insn)  ((uint8_t)(((insn) >> 24) & 0xFFu))
#define LUNARIA_INSN_D(insn)  ((uint16_t)(((insn) >> 16) & 0xFFFFu))
#define LUNARIA_INSN_SD(insn) ((int16_t)(((insn) >> 16) & 0xFFFFu))
#define LUNARIA_INSN_E(insn)  ((int32_t)(insn) >> 8)

/* Opcodes (LBC v3: dense, no duplicate RC/ArenaField aliases) */
enum LunariaOpcode {
    OP_NOP                   = 0x00,
    OP_HALT                  = 0x01,
    OP_MOV                   = 0x02,
    OP_LOAD_IMM              = 0x03,
    OP_LOAD_CONST            = 0x04,
    OP_ADD_I64               = 0x05,
    OP_SUB_I64               = 0x06,
    OP_MUL_I64               = 0x07,
    OP_DIV_I64               = 0x08,
    OP_ADD_F64               = 0x09,
    OP_SUB_F64               = 0x0A,
    OP_MUL_F64               = 0x0B,
    OP_DIV_F64               = 0x0C,
    OP_CMP_EQ                = 0x0D,
    OP_CMP_LT_I64            = 0x0E,
    OP_CMP_LE_I64            = 0x0F,
    OP_JMP                   = 0x10,
    OP_JMP_IF                = 0x11,
    OP_JMP_IF_NOT            = 0x12,
    OP_JMP_BACK              = 0x13,
    OP_CALL                  = 0x14,
    OP_RET                   = 0x15,
    OP_CALL_HOST             = 0x16,
    OP_YIELD                 = 0x17,
    OP_CTX_PUSH              = 0x18,
    OP_CTX_POP               = 0x19,
    OP_ARC_ALLOC             = 0x1A,
    OP_WEAK_NEW              = 0x1B,
    OP_WEAK_UPGRADE          = 0x1C,
    OP_ARENA_ALLOC           = 0x1D,
    OP_JMP_UNLESS_EQ         = 0x1E,
    OP_JMP_UNLESS_LT_I64     = 0x1F,
    OP_JMP_UNLESS_LE_I64     = 0x20,
    OP_ADD_I64_IMM           = 0x21,
    OP_LOOP_IF_LT_I64        = 0x22,
    OP_LOOP_IF_LE_I64        = 0x23,
    OP_LOOP_IF_LT_I64_CONST  = 0x24,
    OP_MOV2                  = 0x25,
    OP_REM_I64               = 0x26,
    OP_BIT_AND               = 0x27,
    OP_BIT_OR                = 0x28,
    OP_BIT_XOR               = 0x29,
    OP_SHL                   = 0x2A,
    OP_SHR                   = 0x2B,
    OP_LOAD_FIELD            = 0x2C,
    OP_STORE_FIELD           = 0x2D,
    OP_ARRAY_NEW             = 0x2E,
    OP_ARRAY_LOAD            = 0x2F,
    OP_ARRAY_STORE           = 0x30,
    OP_ARRAY_LEN             = 0x31,
    OP_ARRAY_SLICE           = 0x32,
    OP_ARRAY_PUSH            = 0x33,
    OP_LOAD_STR              = 0x34,
    OP_CMP_EQ_STR            = 0x35,
    OP_CMP_EQ_F64            = 0x36,
    OP_CMP_LT_F64            = 0x37,
    OP_CMP_LE_F64            = 0x38,
    OP_MAP_FIND              = 0x39,
    OP_REM_U64               = 0x3A,
    OP_SHR_U64               = 0x3B,
    OP_DIV_U64               = 0x3C,
    OP_CMP_LT_U64            = 0x3D,
    OP_CMP_LE_U64            = 0x3E,
    OP_ARR_HDR               = 0x3F,
    OP_ELEM_ADDR             = 0x40,
    OP_BOUNDS_CHECK          = 0x41,
    OP_ELEM_ADDR_UNCHECKED   = 0x42,
    OP_PTR_ADD8              = 0x43,
    OP_PTR_ADD16             = 0x44,
    OP_ARR_GET1_RAW          = 0x45,
    OP_ARR_SET1_RAW          = 0x46,
    OP_LOAD_OFF              = 0x47,
    OP_STORE_OFF             = 0x48,
    OP_COPY_SLOTS            = 0x49,
    OP_ARR_GET1              = 0x4A,
    OP_ARR_SET1              = 0x4B,
    OP_JMP_UNLESS_NE         = 0x4C,
    OP_JMP_UNLESS_GT_I64     = 0x4D,
    OP_JMP_UNLESS_GE_I64     = 0x4E,
    OP_JMP_UNLESS_LT_I64_IMM = 0x4F,
    OP_JMP_UNLESS_EQ_IMM     = 0x50,
    OP_LOOP_IF_GT_I64        = 0x51,
    OP_RETAIN                = 0x52,
    OP_RELEASE               = 0x53,
    OP_PTR_ADD_SCALED        = 0x54,
    OP_MAP_NEW               = 0x55,
    OP_MAP_INSERT            = 0x56,
    OP_MAP_GET               = 0x57,
    OP_CAST                  = 0x58,
    OP_STR_RETAIN            = 0x59,
    OP_STR_RELEASE           = 0x5A,
    OP_STR_LEN               = 0x5B,
    OP_STR_CONCAT            = 0x5C,
    OP_STR_SLICE             = 0x5D,
    OP_FMT_NEW               = 0x5E,
    OP_FMT_PUSH              = 0x5F,
    OP_FMT_FINISH            = 0x60,
    OP_MAP_NEXT              = 0x61,
    OP_COUNT                 = 0x62
};

typedef struct VmContext VmContext;
typedef struct ArcHeap ArcHeap;

/* Intrusive 32-byte ARC header */
typedef struct ArcHeader {
    uint32_t          rc;
    uint8_t           kind;
    uint8_t           flags;
    uint16_t          drop_desc_idx;
    uint64_t          weak_key;
    struct ArcHeader *prev;
    struct ArcHeader *next;
} ArcHeader;

typedef struct ArcBytes {
    ArcHeader header;
    size_t    byte_len;
    size_t    _pad;
} ArcBytes;

typedef struct ArcArray {
    ArcHeader header;
    uint64_t *data;
    uint32_t  len;
    uint32_t  cap;
    uint32_t  elem_width;
    uint32_t  arr_flags;
    uint64_t  _pad;
} ArcArray;

typedef struct ArcMap {
    ArcHeader header;
    uint8_t  *ctrl;
    uint64_t *entries;
    uint32_t  len;
    uint32_t  cap_mask;
    uint32_t  tombstones;
    uint8_t   key_kind;
    uint8_t   val_width;
    uint8_t   entry_stride;
    uint8_t   _pad;
} ArcMap;

typedef struct ArenaSlab {
    struct ArenaSlab *prev;
    uint8_t          *start;
    uint8_t          *end;
    size_t            capacity;
} ArenaSlab;

typedef struct FrameArena {
    uint8_t   *ptr;
    uint8_t   *start;
    uint8_t   *end;
    ArenaSlab *current;
    ArenaSlab *free_slabs;
    size_t     initial_cap;
    size_t     total_bytes;
    size_t     max_total_bytes;
    uint64_t   generation;
} FrameArena;

typedef uint32_t (*HostFn)(VmContext *ctx, uint32_t base_offset);

typedef struct CallFrame {
    uint32_t func_id;
    uint32_t base_offset;
    uint32_t saved_pc;
    uint8_t  ret_reg;
    uint8_t  _pad[3];
} CallFrame;

/* 16-byte fast call frame overlaid via union on ctx->frames_base during fast-path execution.
 * Stores direct pointers so OP_CALL/OP_RET do a single stp/ldp with zero offset math. */
typedef struct FastFrame {
    const uint32_t *ret_pc;
    uint64_t       *caller_base;
} FastFrame;

typedef union VmFrame {
    CallFrame call;
    FastFrame fast;
} VmFrame;

typedef struct FuncEntry {
    uint32_t entry_pc;
    uint32_t max_stack_size;
} FuncEntry;

struct VmContext {
    const uint32_t  *code_base;
    uint64_t        *regs_base;
    const uint64_t  *consts_base;
    VmFrame         *frames_base;
    const HostFn    *host_fns;
    const FuncEntry *func_table;
    ArcHeap         *arc_heap;
    FrameArena      *frame_arena;
    uint64_t        *ctx_stack;
    uint64_t         yield_value;
    uint64_t         fuel;
    uint32_t         code_len;
    uint32_t         pc_idx;
    uint32_t         regs_cap;
    uint32_t         base_offset;
    uint32_t         consts_len;
    uint32_t         frames_cap;
    uint32_t         frame_count;
    uint32_t         status;
    uint32_t         yield_reg;
    uint32_t         host_fns_len;
    uint32_t         func_table_len;
    uint32_t         ctx_cap;
    uint32_t         ctx_len;
    uint32_t         _pad;
};

/* Measured fuel weights (release median ns/op on Apple Silicon, normalized to 1.23 ns/op ALU baseline):
 *   ALU / register / branch :  1.23 ns ->  1 (charged on back-edges as loop-body instruction count)
 *   OP_CALL (+ OP_RET)      :  4.30 ns ->  4
 *   OP_MAP_GET              :  4.93 ns ->  4
 *   OP_CALL_HOST            :  7.13 ns ->  6
 *   OP_ARC_ALLOC            : 20.82 ns -> 17
 *   OP_MAP_NEW              : 21.09 ns -> 17
 *   OP_MAP_INSERT           : 24.12 ns -> 20
 *   OP_STR_SLICE            : 26.25 ns -> 21
 *   OP_STR_CONCAT           : 66.01 ns -> 54
 *   OP_FMT_FINISH           : 80.48 ns -> 65
 */
enum {
    FUEL_COST_CALL       = 4u,
    FUEL_COST_MAP_GET    = 4u,
    FUEL_COST_CALL_HOST  = 6u,
    FUEL_COST_ARC_ALLOC  = 17u,
    FUEL_COST_MAP_NEW    = 17u,
    FUEL_COST_MAP_INSERT = 20u,
    FUEL_COST_STR_SLICE  = 21u,
    FUEL_COST_STR_CONCAT = 54u,
    FUEL_COST_FMT_FINISH = 65u,
};

/* Layout verification against Rust #[repr(C)] definitions */
_Static_assert(sizeof(ArcHeader) == 32, "ArcHeader size must be 32 bytes");
_Static_assert(sizeof(ArcBytes) == 48, "ArcBytes size must be 48 bytes");
_Static_assert(sizeof(ArcArray) == 64, "ArcArray size must be 64 bytes");
_Static_assert(sizeof(ArcMap) == 64, "ArcMap size must be 64 bytes");
_Static_assert(sizeof(FrameArena) == 72, "FrameArena size must be 72 bytes");

_Static_assert(sizeof(CallFrame) == 16, "CallFrame size must be 16 bytes");
_Static_assert(sizeof(FastFrame) == sizeof(CallFrame), "FastFrame must match CallFrame size");
_Static_assert(sizeof(VmFrame) == sizeof(CallFrame), "VmFrame union must be 16 bytes");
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
    offsetof(VmContext, fuel) == 9 * sizeof(void *) + 8,
    "VmContext.fuel offset"
);
_Static_assert(
    offsetof(VmContext, code_len) == 9 * sizeof(void *) + 16,
    "VmContext.code_len offset"
);
_Static_assert(
    sizeof(VmContext) == 9 * sizeof(void *) + 16 + 14 * sizeof(uint32_t),
    "VmContext total size"
);

/* C99 dispatch entry point */
uint32_t lunaria_vm_run(VmContext *ctx);

/* Rust runtime helper functions called by the C99 dispatch kernel (cold/alloc paths) */
uint32_t lunaria_rt_arc_alloc(VmContext *ctx, uint64_t size, uint64_t arc_mask, uint64_t str_mask, uint64_t *out_ptr);
void     lunaria_rt_arc_drop(VmContext *ctx, ArcHeader *hdr);
uint32_t lunaria_rt_array_new(VmContext *ctx, uint8_t width, uint64_t arc_mask, uint64_t str_mask, uint64_t *out_ptr);
uint32_t lunaria_rt_array_push(VmContext *ctx, uint64_t obj, const uint64_t *slots, uint8_t width);
uint32_t lunaria_rt_map_new(VmContext *ctx, uint8_t key_kind, uint8_t val_width, uint64_t *out_ptr);
uint32_t lunaria_rt_map_insert_u64(VmContext *ctx, uint64_t obj, uint64_t key, const uint64_t *val);
uint32_t lunaria_rt_load_str(VmContext *ctx, uint16_t constant, uint64_t *dst);
uint32_t lunaria_rt_str_eq(VmContext *ctx, const uint64_t *lhs, const uint64_t *rhs);
uint32_t lunaria_rt_str_concat(VmContext *ctx, const uint64_t *lhs, const uint64_t *rhs, uint64_t *dst);
uint32_t lunaria_rt_str_slice(VmContext *ctx, const uint64_t *src, uint64_t lo, uint64_t hi, uint64_t *dst);
uint32_t lunaria_rt_fmt_new(VmContext *ctx, uint64_t *out_buf);
uint32_t lunaria_rt_fmt_push(VmContext *ctx, uint64_t buf, const uint64_t *val, uint8_t kind, uint32_t spec);
uint32_t lunaria_rt_fmt_finish(VmContext *ctx, uint64_t buf, uint64_t *dst);
uint32_t lunaria_rt_weak_new(VmContext *ctx, uint64_t obj_ptr, uint64_t *out_key);
uint64_t lunaria_rt_weak_upgrade(VmContext *ctx, uint64_t raw_key);
uint32_t lunaria_rt_arena_alloc(VmContext *ctx, uint64_t size, uint64_t align_shift, uint64_t *out_ptr);

#ifdef __cplusplus
}
#endif

#endif /* LUNARIA_VM_CONTEXT_H */
