#include "vm_context.h"

#include <limits.h>
#include <string.h>

#if defined(__GNUC__) || defined(__clang__)
#define LUNARIA_LIKELY(x)   __builtin_expect(!!(x), 1)
#define LUNARIA_UNLIKELY(x) __builtin_expect(!!(x), 0)
#else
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

static inline int pc_in_bounds(const VmContext *ctx, int64_t target_idx) {
    return target_idx >= 0 && (uint64_t)target_idx < (uint64_t)ctx->code_len;
}

static inline int pc_ptr_in_bounds(const VmContext *ctx, const uint32_t *npc) {
    return npc >= ctx->code_base && (uint64_t)(npc - ctx->code_base) < (uint64_t)ctx->code_len;
}

static inline int reg_in_bounds(const VmContext *ctx, const uint64_t *base, uint32_t reg) {
    uint32_t off = (uint32_t)(base - ctx->regs_base);
    return (uint64_t)off + (uint64_t)reg < (uint64_t)ctx->regs_cap;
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
#define OP_SIG VmContext *ctx, const uint32_t *pc, uint64_t *base, int32_t fuel

typedef uint32_t (*OpHandler)(OP_SIG);
static const OpHandler k_dispatch_table[256];

#define OP_BEGIN(op_enum, fn_name) static uint32_t fn_name(OP_SIG) {
#define OP_END()                   }

#define DISPATCH_TO(next_pc)                                                       \
    do {                                                                           \
        const uint32_t *_npc = (next_pc);                                          \
        if (LUNARIA_UNLIKELY(!pc_ptr_in_bounds(ctx, _npc))) {                      \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                \
        }                                                                          \
        LUNARIA_MUSTTAIL return k_dispatch_table[LUNARIA_INSN_OP(*_npc)](          \
            ctx, _npc, base, fuel);                                                \
    } while (0)

#define DISPATCH_NEXT() DISPATCH_TO(pc + 1)

static uint32_t op_invalid(OP_SIG) {
    return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
}

#include "vm_ops.inc"

#undef OP_BEGIN
#undef OP_END
#undef DISPATCH_TO
#undef DISPATCH_NEXT

#define LUNARIA_OP_TABLE_ENTRY(name, val, fn) [name] = fn,
static const OpHandler k_dispatch_table[256] = {
    LUNARIA_OPCODES(LUNARIA_OP_TABLE_ENTRY)
    [32 ... 255] = op_invalid
};
#undef LUNARIA_OP_TABLE_ENTRY

#endif /* LUNARIA_USE_MUSTTAIL */

uint32_t lunaria_vm_run(VmContext *ctx) {
    if (LUNARIA_UNLIKELY(!validate_entry_ctx(ctx))) {
        return STATUS_TRAP_OOB;
    }
    const uint32_t *pc = ctx->code_base + ctx->pc_idx;
    uint64_t *base = ctx->regs_base + ctx->base_offset;
    int32_t fuel = ctx->fuel;

#if LUNARIA_USE_MUSTTAIL
    return k_dispatch_table[LUNARIA_INSN_OP(*pc)](ctx, pc, base, fuel);
#elif LUNARIA_USE_COMPUTED_GOTO
#define LUNARIA_OP_LABEL_ENTRY(name, val, fn) [name] = &&L_##name,
    static const void *k_labels[256] = {
        LUNARIA_OPCODES(LUNARIA_OP_LABEL_ENTRY)
        [32 ... 255] = &&L_OP_INVALID
    };
#undef LUNARIA_OP_LABEL_ENTRY

#define OP_BEGIN(op_enum, fn_name) L_##op_enum: {
#define OP_END()                   }

#define DISPATCH_TO(next_pc)                                                       \
    do {                                                                           \
        const uint32_t *_npc = (next_pc);                                          \
        if (LUNARIA_UNLIKELY(!pc_ptr_in_bounds(ctx, _npc))) {                      \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                \
        }                                                                          \
        pc = _npc;                                                                 \
        goto *k_labels[LUNARIA_INSN_OP(*pc)];                                      \
    } while (0)

#define DISPATCH_NEXT() DISPATCH_TO(pc + 1)

    DISPATCH_TO(pc);
#include "vm_ops.inc"
L_OP_INVALID:
    return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);

#undef OP_BEGIN
#undef OP_END
#undef DISPATCH_TO
#undef DISPATCH_NEXT

#else /* Switch loop */

#define OP_BEGIN(op_enum, fn_name) case op_enum: {
#define OP_END()                   }
#define DISPATCH_TO(next_pc)                                                       \
    do {                                                                           \
        pc = (next_pc);                                                            \
        continue;                                                                  \
    } while (0)
#define DISPATCH_NEXT() DISPATCH_TO(pc + 1)

    for (;;) {
        if (LUNARIA_UNLIKELY(!pc_ptr_in_bounds(ctx, pc))) {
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

#endif /* LUNARIA_USE_MUSTTAIL / LUNARIA_USE_COMPUTED_GOTO */
}
