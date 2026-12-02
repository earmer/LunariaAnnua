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
    uint64_t fuel,
    uint32_t status
) {
    ctx->pc_idx = (uint32_t)(pc - ctx->code_base);
    ctx->base_offset = (uint32_t)(base - ctx->regs_base);
    ctx->fuel = fuel;
    ctx->status = status;
    return status;
}

static LUNARIA_COLD uint32_t trap_oob(
    VmContext *ctx, const uint32_t *pc, uint64_t *base, uint64_t fuel
) {
    return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
}

static inline uint64_t arithmetic_shr(uint64_t value, uint64_t amount) {
    unsigned shift = (unsigned)(amount & 63u);
    uint64_t sign = 0u - (value >> 63u);
    return ((value ^ sign) >> shift) ^ sign;
}

static inline int is_arc_bytes_kind(uint8_t kind) {
    return kind == ARC_KIND_BYTES || kind == ARC_KIND_STRUCT;
}

static inline void arc_retain_raw(ArcHeader *h) {
    if (h != NULL && !(h->flags & ARC_FLAG_IMMORTAL)) {
        h->rc += 1u;
    }
}

static inline void arc_release_raw(VmContext *ctx, ArcHeader *h) {
    if (h != NULL && !(h->flags & ARC_FLAG_IMMORTAL)) {
        if (--h->rc == 0u) {
            lunaria_rt_arc_drop(ctx, h);
        }
    }
}

static inline int arena_try_alloc_fast(
    FrameArena *arena, uint64_t size, uint8_t align_shift, uint64_t *out
) {
    if (LUNARIA_UNLIKELY(arena == NULL || align_shift >= 31u || size == 0u)) {
        return 0;
    }
    uintptr_t cur = (uintptr_t)arena->ptr;
    uintptr_t start = (uintptr_t)arena->start;
    if (LUNARIA_UNLIKELY(cur < start || size > (uint64_t)(cur - start))) {
        return 0;
    }
    uintptr_t align_mask = ((uintptr_t)1u << align_shift) - 1u;
    uintptr_t next = (cur - (uintptr_t)size) & ~align_mask;
    if (LUNARIA_UNLIKELY(next < start)) {
        return 0;
    }
    arena->ptr = (uint8_t *)next;
    *out = (uint64_t)next;
    return 1;
}

static inline uint64_t map_hash_u64(uint64_t key, uint8_t *out_tag) {
    uint64_t h = key * MAP_HASH_MUL;
    h ^= h >> 32;
    *out_tag = (uint8_t)(MAP_CTRL_OCCUPIED_BIT | (h >> 57));
    return h;
}

/* Bounded open-addressing probe: returns slot index or UINT64_MAX if absent. */
static inline uint64_t map_find_u64_slot(const ArcMap *m, uint64_t key) {
    if (m->ctrl == NULL || m->len == 0u) {
        return UINT64_MAX;
    }
    uint8_t tag;
    uint32_t mask = m->cap_mask;
    uint32_t idx = (uint32_t)map_hash_u64(key, &tag) & mask;
    uint32_t stride = m->entry_stride;
    for (uint32_t step = 0u; step <= mask; step++) {
        uint8_t ctrl = m->ctrl[idx];
        if (ctrl == MAP_CTRL_EMPTY) {
            return UINT64_MAX;
        }
        if (ctrl == tag && m->entries[(size_t)idx * stride] == key) {
            return (uint64_t)idx;
        }
        idx = (idx + 1u) & mask;
    }
    return UINT64_MAX;
}

/* Fast-path u64 insert/update when load factor permits; returns 0 to fall back to Rust rehash. */
static inline int map_try_insert_u64_fast(ArcMap *m, uint64_t key, const uint64_t *val) {
    uint32_t cap = (m->ctrl != NULL) ? (m->cap_mask + 1u) : 0u;
    if (LUNARIA_UNLIKELY(cap == 0u || (m->len + m->tombstones + 1u) * 8u >= cap * 7u)) {
        return 0;
    }
    uint8_t tag;
    uint32_t mask = m->cap_mask;
    uint32_t idx = (uint32_t)map_hash_u64(key, &tag) & mask;
    uint32_t stride = m->entry_stride;
    uint32_t vw = m->val_width;
    uint32_t first_tomb = UINT32_MAX;
    for (uint32_t step = 0u; step <= mask; step++) {
        uint8_t ctrl = m->ctrl[idx];
        if (ctrl == MAP_CTRL_EMPTY) {
            uint32_t dst = (first_tomb != UINT32_MAX) ? first_tomb : idx;
            if (first_tomb != UINT32_MAX) {
                m->tombstones -= 1u;
            }
            m->ctrl[dst] = tag;
            uint64_t *slot = m->entries + (size_t)dst * stride;
            slot[0] = key;
            for (uint32_t k = 0u; k < vw; k++) {
                slot[1u + k] = val[k];
            }
            m->len += 1u;
            return 1;
        }
        if (ctrl == MAP_CTRL_TOMBSTONE) {
            if (first_tomb == UINT32_MAX) {
                first_tomb = idx;
            }
        } else if (ctrl == tag) {
            uint64_t *slot = m->entries + (size_t)idx * stride;
            if (slot[0] == key) {
                for (uint32_t k = 0u; k < vw; k++) {
                    slot[1u + k] = val[k];
                }
                return 1;
            }
        }
        idx = (idx + 1u) & mask;
    }
    return 0;
}

static inline int eval_cast(uint64_t raw, uint8_t kind, uint64_t *out) {
    switch (kind) {
        case CAST_I64_TO_F64:
            *out = f64_to_bits((double)(int64_t)raw);
            return 1;
        case CAST_U64_TO_F64:
            *out = f64_to_bits((double)raw);
            return 1;
        case CAST_F64_TO_I64: {
            double d = bits_to_f64(raw);
            if (d != d) {
                *out = 0u;
            } else if (d >= 9223372036854775808.0) {
                *out = (uint64_t)INT64_MAX;
            } else if (d <= -9223372036854775808.0) {
                *out = (uint64_t)INT64_MIN;
            } else {
                *out = (uint64_t)(int64_t)d;
            }
            return 1;
        }
        case CAST_F64_TO_U64: {
            double d = bits_to_f64(raw);
            if (d != d || d <= 0.0) {
                *out = 0u;
            } else if (d >= 18446744073709551616.0) {
                *out = UINT64_MAX;
            } else {
                *out = (uint64_t)d;
            }
            return 1;
        }
        case CAST_TRUNC_I32:
            *out = (uint64_t)(int64_t)(int32_t)(uint32_t)raw;
            return 1;
        case CAST_TRUNC_U8:
            *out = raw & 0xFFu;
            return 1;
        case CAST_F64_TO_F32:
            *out = f64_to_bits((double)(float)bits_to_f64(raw));
            return 1;
        case CAST_INT_TO_BOOL:
            *out = (raw != 0u) ? 1u : 0u;
            return 1;
        case CAST_F64_TO_BOOL: {
            double v = bits_to_f64(raw);
            *out = (v == v && v != 0.0) ? 1u : 0u;
            return 1;
        }
        default:
            return 0;
    }
}

/* Direct C ArcArray view resolution (zero FFI!) */
typedef struct ArrayBuffer {
    uint64_t *slots;
    uint32_t  len;
    uint32_t  width;
} ArrayBuffer;

static inline int array_view(VmContext *ctx, const uint64_t *reg, unsigned slice,
                             ArrayBuffer *buffer, uint32_t *start, uint32_t *len) {
    (void)ctx;
    *start = 0;
    if (reg[0] == 0) {
        *buffer = (ArrayBuffer){0};
    } else {
        const ArcHeader *hdr = (const ArcHeader *)(uintptr_t)reg[0];
        if (LUNARIA_LIKELY(hdr->kind == ARC_KIND_ARRAY)) {
            const ArcArray *arr = (const ArcArray *)hdr;
            buffer->slots = arr->data;
            buffer->len = arr->len;
            buffer->width = arr->elem_width;
        } else if (hdr->kind == ARC_KIND_MAP) {
            const ArcMap *m = (const ArcMap *)hdr;
            buffer->slots = m->entries;
            buffer->len = (m->ctrl != NULL) ? (m->cap_mask + 1u) : 0u;
            buffer->width = m->entry_stride;
        } else {
            return 0;
        }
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

/* Checked fallback loop (used for tiny register files < 512 slots or non-musttail builds) */
static LUNARIA_COLD uint32_t lunaria_vm_run_checked(VmContext *ctx) {
    const uint32_t *pc = ctx->code_base + ctx->pc_idx;
    uint64_t *base = ctx->regs_base + ctx->base_offset;
    uint64_t fuel = ctx->fuel;
    const uint32_t *code_end = ctx->code_base + ctx->code_len;
    uint32_t regs_left = ctx->regs_cap - ctx->base_offset;

#define LUNARIA_FAST_PATH 0
#define TRAP_OOB() return trap_oob(ctx, pc, base, fuel)
#define TRAP_EXIT(st) return trap_exit(ctx, pc, base, fuel, (st))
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
#undef TRAP_OOB
#undef TRAP_EXIT
#undef LUNARIA_FAST_PATH
}

#if LUNARIA_USE_MUSTTAIL

#define LUNARIA_MUSTTAIL __attribute__((musttail))
#if defined(__clang__) && __has_attribute(preserve_none)
#define LUNARIA_PRESERVE_NONE __attribute__((preserve_none))
#else
#define LUNARIA_PRESERVE_NONE
#endif

/* 6-register hot signature: (ctx, pc, base, fuel, table, fp).
   Entered only when `base_offset + FAST_PATH_REG_WINDOW <= regs_cap` (guaranteed by entry & OP_CALL),
   so every u8 register index + u8 width is in-bounds with ZERO per-op reg checks!
   A sentinel 0xFF at code_base[code_len] guarantees fallthrough traps with ZERO pc checks! */
typedef uint32_t (LUNARIA_PRESERVE_NONE *OpHandler)(
    VmContext *ctx, const uint32_t *pc, uint64_t *base, uint64_t fuel,
    const void *table, VmFrame *fp);
#define OP_SIG VmContext *ctx, const uint32_t *pc, uint64_t *base, uint64_t fuel, \
               const void *table, VmFrame *fp

static const OpHandler k_dispatch_table[256];

static LUNARIA_COLD void sync_fast_to_call_frames(VmContext *ctx, VmFrame *fp) {
    VmFrame *base_fp = ctx->frames_base;
    uint32_t count = (uint32_t)(fp - base_fp);
    const uint32_t *code_end = ctx->code_base + ctx->code_len;
    ctx->frame_count = count;
    for (uint32_t i = 0u; i < count; i++) {
        FastFrame ff = base_fp[i].fast;
        uint32_t func_id = 0u;
        uint8_t ret_reg = 0u;
        if (ff.ret_pc > ctx->code_base && ff.ret_pc <= code_end) {
            uint32_t call_insn = ff.ret_pc[-1];
            func_id = LUNARIA_INSN_B(call_insn);
            ret_reg = LUNARIA_INSN_C(call_insn);
        }
        base_fp[i].call = (CallFrame){
            .func_id = func_id,
            .base_offset = (uint32_t)(ff.caller_base - ctx->regs_base),
            .saved_pc = (uint32_t)(ff.ret_pc - ctx->code_base),
            .ret_reg = ret_reg,
            ._pad = {0, 0, 0},
        };
    }
}

static LUNARIA_COLD VmFrame *rebuild_fast_from_call_frames(VmContext *ctx) {
    VmFrame *base_fp = ctx->frames_base;
    uint32_t count = ctx->frame_count;
    for (uint32_t i = 0u; i < count; i++) {
        CallFrame cf = base_fp[i].call;
        base_fp[i].fast = (FastFrame){
            .ret_pc = ctx->code_base + cf.saved_pc,
            .caller_base = ctx->regs_base + cf.base_offset,
        };
    }
    return base_fp + count;
}

static LUNARIA_COLD LUNARIA_PRESERVE_NONE uint32_t trap_oob_fast(OP_SIG) {
    (void)table;
    sync_fast_to_call_frames(ctx, fp);
    return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
}

static LUNARIA_COLD uint32_t trap_status_fast(
    VmContext *ctx, const uint32_t *pc, uint64_t *base, uint64_t fuel, VmFrame *fp, uint32_t st
) {
    sync_fast_to_call_frames(ctx, fp);
    return trap_exit(ctx, pc, base, fuel, st);
}

/* Transitions a valid OP_CALL into the checked loop when remaining regs < FAST_PATH_REG_WINDOW. */
static LUNARIA_COLD uint32_t op_call_fallback_checked(
    VmContext *ctx, const uint32_t *ret_pc, uint64_t *caller_base,
    uint64_t fuel, VmFrame *fp, uint8_t win_off, uint32_t entry_pc
) {
    fp->fast.ret_pc = ret_pc;
    fp->fast.caller_base = caller_base;
    fp += 1;
    sync_fast_to_call_frames(ctx, fp);
    ctx->pc_idx = entry_pc;
    ctx->base_offset = (uint32_t)(caller_base - ctx->regs_base) + (uint32_t)win_off;
    ctx->fuel = fuel;
    return lunaria_vm_run_checked(ctx);
}

#define LUNARIA_FAST_PATH 1
#define TRAP_OOB() LUNARIA_MUSTTAIL return trap_oob_fast(ctx, pc, base, fuel, table, fp)
#define TRAP_EXIT(st) return trap_status_fast(ctx, pc, base, fuel, fp, (st))
#define OP_BEGIN(op_enum, fn_name) static LUNARIA_PRESERVE_NONE uint32_t fn_name(OP_SIG) {
#define OP_END()                   }

#define DISPATCH_NEXT()                                                            \
    do {                                                                           \
        const uint32_t *_npc = pc + 1;                                             \
        const OpHandler *_tbl = (const OpHandler *)table;                          \
        LUNARIA_MUSTTAIL return _tbl[LUNARIA_INSN_OP(*_npc)](                      \
            ctx, _npc, base, fuel, table, fp);                                     \
    } while (0)

#define DISPATCH_TO(next_pc)                                                       \
    do {                                                                           \
        const uint32_t *_npc = (next_pc);                                          \
        const OpHandler *_tbl = (const OpHandler *)table;                          \
        LUNARIA_MUSTTAIL return _tbl[LUNARIA_INSN_OP(*_npc)](                      \
            ctx, _npc, base, fuel, table, fp);                                     \
    } while (0)

static LUNARIA_PRESERVE_NONE uint32_t op_invalid(OP_SIG) {
    LUNARIA_MUSTTAIL return trap_oob_fast(ctx, pc, base, fuel, table, fp);
}

#include "vm_ops.inc"

#undef OP_BEGIN
#undef OP_END
#undef DISPATCH_TO
#undef DISPATCH_NEXT
#undef TRAP_OOB
#undef TRAP_EXIT
#undef LUNARIA_FAST_PATH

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
    [OP_ARR_HDR] = op_arr_hdr,
    [OP_ELEM_ADDR] = op_elem_addr,
    [OP_BOUNDS_CHECK] = op_bounds_check,
    [OP_ELEM_ADDR_UNCHECKED] = op_elem_addr_unchecked,
    [OP_PTR_ADD8] = op_ptr_add8,
    [OP_PTR_ADD16] = op_ptr_add16,
    [OP_ARR_GET1_RAW] = op_arr_get1_raw,
    [OP_ARR_SET1_RAW] = op_arr_set1_raw,
    [OP_LOAD_OFF] = op_load_off,
    [OP_STORE_OFF] = op_store_off,
    [OP_COPY_SLOTS] = op_copy_slots,
    [OP_ARR_GET1] = op_arr_get1,
    [OP_ARR_SET1] = op_arr_set1,
    [OP_JMP_UNLESS_NE] = op_jmp_unless_ne,
    [OP_JMP_UNLESS_GT_I64] = op_jmp_unless_gt_i64,
    [OP_JMP_UNLESS_GE_I64] = op_jmp_unless_ge_i64,
    [OP_JMP_UNLESS_LT_I64_IMM] = op_jmp_unless_lt_i64_imm,
    [OP_JMP_UNLESS_EQ_IMM] = op_jmp_unless_eq_imm,
    [OP_LOOP_IF_GT_I64] = op_loop_if_gt_i64,
    [OP_RETAIN] = op_retain,
    [OP_RELEASE] = op_release,
    [OP_PTR_ADD_SCALED] = op_ptr_add_scaled,
    [OP_MAP_NEW] = op_map_new,
    [OP_MAP_INSERT] = op_map_insert,
    [OP_MAP_GET] = op_map_get,
    [OP_CAST] = op_cast,
    [OP_STR_RETAIN] = op_str_retain,
    [OP_STR_RELEASE] = op_str_release,
    [OP_STR_LEN] = op_str_len,
    [OP_STR_CONCAT] = op_str_concat,
    [OP_STR_SLICE] = op_str_slice,
    [OP_FMT_NEW] = op_fmt_new,
    [OP_FMT_PUSH] = op_fmt_push,
    [OP_FMT_FINISH] = op_fmt_finish,
    [OP_MAP_NEXT] = op_map_next,
    [OP_COUNT ... 255]     = op_invalid
};

uint32_t lunaria_vm_run(VmContext *ctx) {
    if (LUNARIA_UNLIKELY(!validate_entry_ctx(ctx))) {
        return STATUS_TRAP_OOB;
    }
    if (LUNARIA_UNLIKELY(ctx->regs_cap < FAST_PATH_REG_WINDOW ||
                         ctx->base_offset > ctx->regs_cap - FAST_PATH_REG_WINDOW)) {
        return lunaria_vm_run_checked(ctx);
    }
    const uint32_t *pc = ctx->code_base + ctx->pc_idx;
    uint64_t *base = ctx->regs_base + ctx->base_offset;
    uint64_t fuel = ctx->fuel;
    VmFrame *fp = (ctx->frame_count == 0u)
        ? ctx->frames_base
        : rebuild_fast_from_call_frames(ctx);
    return k_dispatch_table[LUNARIA_INSN_OP(*pc)](ctx, pc, base, fuel, k_dispatch_table, fp);
}

#else

uint32_t lunaria_vm_run(VmContext *ctx) {
    if (LUNARIA_UNLIKELY(!validate_entry_ctx(ctx))) {
        return STATUS_TRAP_OOB;
    }
    return lunaria_vm_run_checked(ctx);
}

#endif /* LUNARIA_USE_MUSTTAIL */
