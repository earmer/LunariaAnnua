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
        if (h->rc == UINT32_MAX) {
            h->flags |= ARC_FLAG_IMMORTAL;
        } else {
            h->rc += 1u;
        }
    }
}

static inline void arc_release_raw(VmContext *ctx, ArcHeader *h) {
    if (h != NULL && !(h->flags & ARC_FLAG_IMMORTAL) && h->rc > 0u) {
        if (--h->rc == 0u) {
            lunaria_rt_arc_drop(ctx, h);
        }
    }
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
    uint64_t cap = (m->ctrl != NULL) ? ((uint64_t)m->cap_mask + 1u) : 0u;
    uint64_t used = (uint64_t)m->len + (uint64_t)m->tombstones + 1u;
    if (LUNARIA_UNLIKELY(cap == 0u || used * 8u >= cap * 7u)) {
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

/* Single fully-checked VM dispatch loop */
uint32_t lunaria_vm_run(VmContext *ctx) {
    if (LUNARIA_UNLIKELY(!validate_entry_ctx(ctx))) {
        return STATUS_TRAP_OOB;
    }
    const uint32_t *pc = ctx->code_base + ctx->pc_idx;
    uint64_t *base = ctx->regs_base + ctx->base_offset;
    uint64_t fuel = ctx->fuel;
    const uint32_t *code_end = ctx->code_base + ctx->code_len;
    uint32_t regs_left = ctx->regs_cap - ctx->base_offset;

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
}
