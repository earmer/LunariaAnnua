#include "vm_context.h"

#include <limits.h>
#include <string.h>

#if defined(__GNUC__) || defined(__clang__)
#define LUNARIA_COLD __attribute__((cold, noinline))
#define LUNARIA_LIKELY(x)   __builtin_expect(!!(x), 1)
#define LUNARIA_UNLIKELY(x) __builtin_expect(!!(x), 0)
#else
#define LUNARIA_COLD
#define LUNARIA_LIKELY(x)   (x)
#define LUNARIA_UNLIKELY(x) (x)
#endif

/* Compiler capability detection: musttail -> computed goto -> switch */
#if !defined(LUNARIA_FORCE_SWITCH) && !defined(LUNARIA_FORCE_COMPUTED_GOTO) && \
    defined(__has_attribute)
#if __has_attribute(musttail) && (defined(__clang__) || (defined(__GNUC__) && __GNUC__ >= 15))
#define LUNARIA_USE_MUSTTAIL 1
#endif
#endif

#ifndef LUNARIA_USE_MUSTTAIL
#define LUNARIA_USE_MUSTTAIL 0
#endif

#if !LUNARIA_USE_MUSTTAIL && !defined(LUNARIA_FORCE_SWITCH) && \
    (defined(__GNUC__) || defined(__clang__))
#define LUNARIA_USE_COMPUTED_GOTO 1
#else
#define LUNARIA_USE_COMPUTED_GOTO 0
#endif

static inline double bits_to_f64(uint64_t bits) {
    double v;
    memcpy(&v, &bits, sizeof(v));
    return v;
}

static inline uint64_t f64_to_bits(double v) {
    uint64_t bits;
    memcpy(&bits, &v, sizeof(bits));
    return bits;
}

static inline uint32_t trap_exit(
    VmContext *ctx,
    const uint32_t *pc,
    uint64_t *base,
    int32_t fuel,
    uint32_t status
) {
    ctx->pc_idx = (uint32_t)(pc - ctx->code_base);
    ctx->base_offset = (uint32_t)(base - ctx->regs_base);
    ctx->fuel = fuel;
    ctx->status = status;
    return status;
}

static LUNARIA_COLD uint32_t trap_oob(
    VmContext *ctx, const uint32_t *pc, uint64_t *base, int32_t fuel
) {
    return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
}

static inline uint64_t arithmetic_shr(uint64_t value, uint64_t amount) {
    unsigned shift = (unsigned)(amount & 63u);
    uint64_t sign = 0u - (value >> 63u);
    return ((value ^ sign) >> shift) ^ sign;
}

/* A slice holds the array handle plus packed u32 start and length. Resolve
   the current buffer on every access so push can reallocate it. */
static inline int array_view(VmContext *ctx, const uint64_t *reg, unsigned slice,
                             ArrayBuffer *buffer, uint32_t *start, uint32_t *len) {
    *start = 0;
    if (reg[0] == 0) {
        *buffer = (ArrayBuffer){0};
    } else if (lunaria_rt_array_buffer(ctx, reg[0], buffer) != STATUS_OK) {
        return 0;
    }
    *len = buffer->len;
    if (slice) {
        *start = (uint32_t)(reg[1] >> 32);
        *len = (uint32_t)reg[1];
        return *start <= buffer->len && *len <= buffer->len - *start;
    }
    return 1;
}

static inline int pc_in_bounds(const VmContext *ctx, int64_t target_idx) {
    return target_idx >= 0 && (uint64_t)target_idx < (uint64_t)ctx->code_len;
}

static inline int reg_in_bounds(uint32_t regs_left, uint32_t reg) {
    return reg < regs_left;
}

static inline int validate_entry_ctx(VmContext *ctx) {
    if (LUNARIA_UNLIKELY(ctx == NULL || ctx->code_base == NULL || ctx->regs_base == NULL ||
                         ctx->pc_idx >= ctx->code_len || ctx->base_offset >= ctx->regs_cap)) {
        if (ctx != NULL) {
            ctx->status = STATUS_TRAP_OOB;
        }
        return 0;
    }
    return 1;
}

#if LUNARIA_USE_MUSTTAIL

#define LUNARIA_MUSTTAIL __attribute__((musttail))
#define OP_SIG VmContext *ctx, const uint32_t *pc, uint64_t *base, int32_t fuel, \
               const uint32_t *code_end, uint32_t regs_left

typedef uint32_t (*OpHandler)(OP_SIG);
static const OpHandler k_dispatch_table[256];

#define OP_BEGIN(op_enum, fn_name) static uint32_t fn_name(OP_SIG) {
#define OP_END()                   }

#define DISPATCH_CHECKED(next_pc, check_start)                                     \
    do {                                                                           \
        const uint32_t *_npc = (next_pc);                                          \
        if (LUNARIA_UNLIKELY(_npc >= code_end || (check_start && _npc < ctx->code_base))) { \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                \
        }                                                                          \
        uint8_t _op = LUNARIA_INSN_OP(*_npc);                                      \
        LUNARIA_MUSTTAIL return k_dispatch_table[_op](ctx, _npc, base, fuel, code_end, regs_left); \
    } while (0)

#define DISPATCH_TO(next_pc) DISPATCH_CHECKED(next_pc, 1)
/* Dispatch starts at a valid pc, so fallthrough only needs the upper bound. */
#define DISPATCH_NEXT() DISPATCH_CHECKED(pc + 1, 0)

static uint32_t op_invalid(OP_SIG) {
    (void)code_end;
    (void)regs_left;
    return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
}

#include "vm_ops.inc"

#undef OP_BEGIN
#undef OP_END
#undef DISPATCH_TO
#undef DISPATCH_NEXT
#undef DISPATCH_CHECKED

static const OpHandler k_dispatch_table[256] = {
    [OP_NOP]          = op_nop,
    [OP_HALT]         = op_halt,
    [OP_MOV]          = op_mov,
    [OP_LOAD_IMM]     = op_load_imm,
    [OP_LOAD_CONST]   = op_load_const,
    [OP_ADD_I64]      = op_add_i64,
    [OP_SUB_I64]      = op_sub_i64,
    [OP_MUL_I64]      = op_mul_i64,
    [OP_DIV_I64]      = op_div_i64,
    [OP_ADD_F64]      = op_add_f64,
    [OP_SUB_F64]      = op_sub_f64,
    [OP_MUL_F64]      = op_mul_f64,
    [OP_DIV_F64]      = op_div_f64,
    [OP_CMP_EQ]       = op_cmp_eq,
    [OP_CMP_LT_I64]   = op_cmp_lt_i64,
    [OP_CMP_LE_I64]   = op_cmp_le_i64,
    [OP_JMP]          = op_jmp,
    [OP_JMP_IF]       = op_jmp_if,
    [OP_JMP_IF_NOT]   = op_jmp_if_not,
    [OP_JMP_BACK]     = op_jmp_back,
    [OP_CALL]         = op_call,
    [OP_RET]          = op_ret,
    [OP_CALL_HOST]    = op_call_host,
    [OP_YIELD]        = op_yield,
    [OP_CTX_PUSH]     = op_ctx_push,
    [OP_CTX_POP]      = op_ctx_pop,
    [OP_ARC_ALLOC]    = op_arc_alloc,
    [OP_RC_INC]       = op_rc_inc,
    [OP_RC_DEC]       = op_rc_dec,
    [OP_WEAK_NEW]     = op_weak_new,
    [OP_WEAK_UPGRADE] = op_weak_upgrade,
    [OP_ARENA_ALLOC]  = op_arena_alloc,
    [OP_JMP_UNLESS_EQ]     = op_jmp_unless_eq,
    [OP_JMP_UNLESS_LT_I64] = op_jmp_unless_lt_i64,
    [OP_JMP_UNLESS_LE_I64] = op_jmp_unless_le_i64,
    [OP_ADD_I64_IMM]       = op_add_i64_imm,
    [OP_LOOP_IF_LT_I64]    = op_loop_if_lt_i64,
    [OP_LOOP_IF_LE_I64]    = op_loop_if_le_i64,
    [OP_LOOP_IF_LT_I64_CONST] = op_loop_if_lt_i64_const,
    [OP_MOV2]                = op_mov2,
    [OP_REM_I64] = op_rem_i64,
    [OP_BIT_AND] = op_bit_and,
    [OP_BIT_OR] = op_bit_or,
    [OP_BIT_XOR] = op_bit_xor,
    [OP_SHL] = op_shl,
    [OP_SHR] = op_shr,
    [OP_LOAD_FIELD] = op_load_field,
    [OP_STORE_FIELD] = op_store_field,
    [OP_LOAD_ARENA_FIELD] = op_load_arena_field,
    [OP_STORE_ARENA_FIELD] = op_store_arena_field,
    [OP_ARRAY_NEW] = op_array_new,
    [OP_ARRAY_LOAD] = op_array_load,
    [OP_ARRAY_STORE] = op_array_store,
    [OP_ARRAY_LEN] = op_array_len,
    [OP_ARRAY_SLICE] = op_array_slice,
    [OP_ARRAY_PUSH] = op_array_push,
    [OP_LOAD_STR] = op_load_str,
    [OP_CMP_EQ_STR] = op_cmp_eq_str,
    [OP_CMP_EQ_F64] = op_cmp_eq_f64,
    [OP_CMP_LT_F64] = op_cmp_lt_f64,
    [OP_CMP_LE_F64] = op_cmp_le_f64,
    [OP_MAP_FIND] = op_map_find,
    [OP_REM_U64] = op_rem_u64,
    [OP_SHR_U64] = op_shr_u64,
    [OP_DIV_U64] = op_div_u64,
    [OP_CMP_LT_U64] = op_cmp_lt_u64,
    [OP_CMP_LE_U64] = op_cmp_le_u64,
    [OP_COUNT ... 255]     = op_invalid
};

uint32_t lunaria_vm_run(VmContext *ctx) {
    if (LUNARIA_UNLIKELY(!validate_entry_ctx(ctx))) {
        return STATUS_TRAP_OOB;
    }
    const uint32_t *pc = ctx->code_base + ctx->pc_idx;
    uint64_t *base = ctx->regs_base + ctx->base_offset;
    int32_t fuel = ctx->fuel;
    uint8_t op = LUNARIA_INSN_OP(*pc);
    return k_dispatch_table[op](ctx, pc, base, fuel, ctx->code_base + ctx->code_len,
                                ctx->regs_cap - ctx->base_offset);
}

#else /* Fallback: Computed Goto or Switch loop with MAX_CALL_DEPTH = 256 */

uint32_t lunaria_vm_run(VmContext *ctx) {
    if (LUNARIA_UNLIKELY(!validate_entry_ctx(ctx))) {
        return STATUS_TRAP_OOB;
    }

    const uint32_t *pc = ctx->code_base + ctx->pc_idx;
    uint64_t *base = ctx->regs_base + ctx->base_offset;
    int32_t fuel = ctx->fuel;
    const uint32_t *code_end = ctx->code_base + ctx->code_len;
    uint32_t regs_left = ctx->regs_cap - ctx->base_offset;

#if LUNARIA_USE_COMPUTED_GOTO
    static const void *k_labels[OP_COUNT] = {
        &&L_OP_NOP, &&L_OP_HALT, &&L_OP_MOV, &&L_OP_LOAD_IMM,
        &&L_OP_LOAD_CONST, &&L_OP_ADD_I64, &&L_OP_SUB_I64, &&L_OP_MUL_I64,
        &&L_OP_DIV_I64, &&L_OP_ADD_F64, &&L_OP_SUB_F64, &&L_OP_MUL_F64,
        &&L_OP_DIV_F64, &&L_OP_CMP_EQ, &&L_OP_CMP_LT_I64, &&L_OP_CMP_LE_I64,
        &&L_OP_JMP, &&L_OP_JMP_IF, &&L_OP_JMP_IF_NOT, &&L_OP_JMP_BACK,
        &&L_OP_CALL, &&L_OP_RET, &&L_OP_CALL_HOST, &&L_OP_YIELD,
        &&L_OP_CTX_PUSH, &&L_OP_CTX_POP, &&L_OP_ARC_ALLOC, &&L_OP_RC_INC,
        &&L_OP_RC_DEC, &&L_OP_WEAK_NEW, &&L_OP_WEAK_UPGRADE, &&L_OP_ARENA_ALLOC,
        &&L_OP_JMP_UNLESS_EQ, &&L_OP_JMP_UNLESS_LT_I64, &&L_OP_JMP_UNLESS_LE_I64,
        &&L_OP_ADD_I64_IMM, &&L_OP_LOOP_IF_LT_I64, &&L_OP_LOOP_IF_LE_I64,
        &&L_OP_LOOP_IF_LT_I64_CONST, &&L_OP_MOV2,
        &&L_OP_REM_I64, &&L_OP_BIT_AND, &&L_OP_BIT_OR, &&L_OP_BIT_XOR, &&L_OP_SHL, &&L_OP_SHR,
        &&L_OP_LOAD_FIELD, &&L_OP_STORE_FIELD, &&L_OP_LOAD_ARENA_FIELD, &&L_OP_STORE_ARENA_FIELD,
        &&L_OP_ARRAY_NEW, &&L_OP_ARRAY_LOAD, &&L_OP_ARRAY_STORE,
        &&L_OP_ARRAY_LEN, &&L_OP_ARRAY_SLICE, &&L_OP_ARRAY_PUSH,
        &&L_OP_LOAD_STR, &&L_OP_CMP_EQ_STR, &&L_OP_CMP_EQ_F64,
        &&L_OP_CMP_LT_F64, &&L_OP_CMP_LE_F64, &&L_OP_MAP_FIND,
        &&L_OP_REM_U64, &&L_OP_SHR_U64, &&L_OP_DIV_U64, &&L_OP_CMP_LT_U64, &&L_OP_CMP_LE_U64
    };

#define OP_BEGIN(op_enum, fn_name) L_##op_enum: {
#define OP_END()                   }

#define DISPATCH_CHECKED(next_pc, check_start)                                     \
    do {                                                                           \
        const uint32_t *_npc = (next_pc);                                          \
        if (LUNARIA_UNLIKELY(_npc >= code_end || (check_start && _npc < ctx->code_base))) { \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                \
        }                                                                          \
        pc = _npc;                                                                 \
        uint8_t _op = LUNARIA_INSN_OP(*pc);                                        \
        if (LUNARIA_UNLIKELY(_op >= OP_COUNT)) {                                   \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                \
        }                                                                          \
        goto *k_labels[_op];                                                       \
    } while (0)

#define DISPATCH_TO(next_pc) DISPATCH_CHECKED(next_pc, 1)
#define DISPATCH_NEXT() DISPATCH_CHECKED(pc + 1, 0)

    DISPATCH_TO(pc);
#include "vm_ops.inc"

#undef OP_BEGIN
#undef OP_END
#undef DISPATCH_TO
#undef DISPATCH_NEXT
#undef DISPATCH_CHECKED

#else /* Switch loop */

#define OP_BEGIN(op_enum, fn_name) case op_enum: {
#define OP_END()                   }
#define DISPATCH_TO(next_pc)                                                       \
    do {                                                                           \
        pc = (next_pc);                                                            \
        goto dispatch;                                                             \
    } while (0)
#define DISPATCH_NEXT() DISPATCH_TO(pc + 1)

    for (;;) {
    dispatch:
        if (LUNARIA_UNLIKELY(pc < ctx->code_base || pc >= code_end)) {
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
        }
        switch (LUNARIA_INSN_OP(*pc)) {
#include "vm_ops.inc"
        default:
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
        }
    }

#undef OP_BEGIN
#undef OP_END
#undef DISPATCH_TO
#undef DISPATCH_NEXT

#endif /* LUNARIA_USE_COMPUTED_GOTO */
}

#endif /* LUNARIA_USE_MUSTTAIL */
