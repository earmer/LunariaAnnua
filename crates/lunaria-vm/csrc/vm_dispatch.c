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

static inline int reg_in_bounds(const VmContext *ctx, const uint64_t *base, uint32_t reg) {
    uint32_t off = (uint32_t)(base - ctx->regs_base);
    return (uint64_t)off + (uint64_t)reg < (uint64_t)ctx->regs_cap;
}

#if LUNARIA_USE_MUSTTAIL

#define LUNARIA_MUSTTAIL __attribute__((musttail))
#define OP_SIG VmContext *ctx, const uint32_t *pc, uint64_t *base, int32_t fuel

typedef uint32_t (*OpHandler)(OP_SIG);
static const OpHandler k_dispatch_table[256];

#define DISPATCH_TO(next_pc)                                                    \
    do {                                                                        \
        const uint32_t *_npc = (next_pc);                                       \
        if (LUNARIA_UNLIKELY(_npc < ctx->code_base ||                           \
                             (uint64_t)(_npc - ctx->code_base) >= ctx->code_len)) { \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);             \
        }                                                                       \
        uint8_t _op = LUNARIA_INSN_OP(*_npc);                                   \
        LUNARIA_MUSTTAIL return k_dispatch_table[_op](ctx, _npc, base, fuel);   \
    } while (0)

#define DISPATCH_NEXT() DISPATCH_TO(pc + 1)

static uint32_t op_invalid(OP_SIG) {
    return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
}

static uint32_t op_nop(OP_SIG) {
    DISPATCH_NEXT();
}

static uint32_t op_halt(OP_SIG) {
    return trap_exit(ctx, pc + 1, base, fuel, STATUS_OK);
}

static uint32_t op_mov(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = base[b];
    DISPATCH_NEXT();
}

static uint32_t op_load_imm(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    int16_t d = LUNARIA_INSN_SD(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = (uint64_t)(int64_t)d;
    DISPATCH_NEXT();
}

static uint32_t op_load_const(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint16_t d = LUNARIA_INSN_D(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || (uint32_t)d >= ctx->consts_len)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = ctx->consts_base[d];
    DISPATCH_NEXT();
}

static uint32_t op_add_i64(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = base[b] + base[c];
    DISPATCH_NEXT();
}

static uint32_t op_sub_i64(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = base[b] - base[c];
    DISPATCH_NEXT();
}

static uint32_t op_mul_i64(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = base[b] * base[c];
    DISPATCH_NEXT();
}

static uint32_t op_div_i64(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    int64_t lhs = (int64_t)base[b];
    int64_t rhs = (int64_t)base[c];
    if (LUNARIA_UNLIKELY(rhs == 0)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    if (LUNARIA_UNLIKELY(lhs == INT64_MIN && rhs == -1)) {
        base[a] = (uint64_t)INT64_MIN;
    } else {
        base[a] = (uint64_t)(lhs / rhs);
    }
    DISPATCH_NEXT();
}

static uint32_t op_add_f64(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = f64_to_bits(bits_to_f64(base[b]) + bits_to_f64(base[c]));
    DISPATCH_NEXT();
}

static uint32_t op_sub_f64(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = f64_to_bits(bits_to_f64(base[b]) - bits_to_f64(base[c]));
    DISPATCH_NEXT();
}

static uint32_t op_mul_f64(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = f64_to_bits(bits_to_f64(base[b]) * bits_to_f64(base[c]));
    DISPATCH_NEXT();
}

static uint32_t op_div_f64(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = f64_to_bits(bits_to_f64(base[b]) / bits_to_f64(base[c]));
    DISPATCH_NEXT();
}

static uint32_t op_cmp_eq(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = (base[b] == base[c]) ? 1u : 0u;
    DISPATCH_NEXT();
}

static uint32_t op_cmp_lt_i64(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = ((int64_t)base[b] < (int64_t)base[c]) ? 1u : 0u;
    DISPATCH_NEXT();
}

static uint32_t op_cmp_le_i64(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                         !reg_in_bounds(ctx, base, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = ((int64_t)base[b] <= (int64_t)base[c]) ? 1u : 0u;
    DISPATCH_NEXT();
}

static uint32_t op_jmp(OP_SIG) {
    int32_t offset = LUNARIA_INSN_E(*pc);
    int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)offset;
    if (LUNARIA_UNLIKELY(!pc_in_bounds(ctx, target))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    DISPATCH_TO(ctx->code_base + target);
}

static uint32_t op_jmp_if(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    int16_t d = LUNARIA_INSN_SD(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    if (base[a] != 0u) {
        int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)d;
        if (LUNARIA_UNLIKELY(!pc_in_bounds(ctx, target))) {
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
        }
        DISPATCH_TO(ctx->code_base + target);
    }
    DISPATCH_NEXT();
}

static uint32_t op_jmp_if_not(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    int16_t d = LUNARIA_INSN_SD(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    if (base[a] == 0u) {
        int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)d;
        if (LUNARIA_UNLIKELY(!pc_in_bounds(ctx, target))) {
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
        }
        DISPATCH_TO(ctx->code_base + target);
    }
    DISPATCH_NEXT();
}

static uint32_t op_jmp_back(OP_SIG) {
    fuel -= 1;
    if (LUNARIA_UNLIKELY(fuel <= 0)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_FUEL);
    }
    int32_t offset = LUNARIA_INSN_E(*pc);
    int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)offset;
    if (LUNARIA_UNLIKELY(!pc_in_bounds(ctx, target))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    DISPATCH_TO(ctx->code_base + target);
}

static uint32_t op_call(OP_SIG) {
    fuel -= 1;
    if (LUNARIA_UNLIKELY(fuel <= 0)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_FUEL);
    }
    uint32_t insn = *pc;
    uint8_t win_off = LUNARIA_INSN_A(insn);
    uint8_t func_id = LUNARIA_INSN_B(insn);
    uint8_t ret_reg = LUNARIA_INSN_C(insn);

    if (LUNARIA_UNLIKELY((uint32_t)func_id >= ctx->func_table_len ||
                         ctx->frame_count >= ctx->frames_cap ||
                         ctx->frame_count >= MAX_CALL_DEPTH)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    FuncEntry entry = ctx->func_table[func_id];
    uint32_t old_base_offset = (uint32_t)(base - ctx->regs_base);
    uint64_t new_base_offset = (uint64_t)old_base_offset + (uint64_t)win_off;
    if (LUNARIA_UNLIKELY(new_base_offset + (uint64_t)entry.max_stack_size > (uint64_t)ctx->regs_cap ||
                         entry.entry_pc >= ctx->code_len)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }

    CallFrame *frame = &ctx->frames_base[ctx->frame_count++];
    frame->func_id = func_id;
    frame->base_offset = old_base_offset;
    frame->saved_pc = (uint32_t)((pc + 1) - ctx->code_base);
    frame->ret_reg = ret_reg;
    frame->_pad[0] = 0;
    frame->_pad[1] = 0;
    frame->_pad[2] = 0;

    /* Re-anchor register window */
    ctx->base_offset = (uint32_t)new_base_offset;
    base = ctx->regs_base + ctx->base_offset;
    DISPATCH_TO(ctx->code_base + entry.entry_pc);
}

static uint32_t op_ret(OP_SIG) {
    uint8_t a = LUNARIA_INSN_A(*pc);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    uint64_t ret_val = base[a];
    if (ctx->frame_count == 0u) {
        base[0] = ret_val;
        return trap_exit(ctx, pc + 1, base, fuel, STATUS_OK);
    }
    CallFrame frame = ctx->frames_base[--ctx->frame_count];
    /* Re-anchor register window */
    ctx->base_offset = frame.base_offset;
    base = ctx->regs_base + ctx->base_offset;
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, frame.ret_reg))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[frame.ret_reg] = ret_val;
    DISPATCH_TO(ctx->code_base + frame.saved_pc);
}

static uint32_t op_call_host(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint16_t fn_id = LUNARIA_INSN_D(insn);
    if (LUNARIA_UNLIKELY((uint32_t)fn_id >= ctx->host_fns_len)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    /* Save indices before host call (Re-anchoring Rule) */
    ctx->pc_idx = (uint32_t)((pc + 1) - ctx->code_base);
    ctx->base_offset = (uint32_t)(base - ctx->regs_base);
    ctx->fuel = fuel;

    uint32_t status = ctx->host_fns[fn_id](ctx, ctx->base_offset + (uint32_t)a);
    if (LUNARIA_UNLIKELY(status != STATUS_OK)) {
        ctx->status = status;
        return status;
    }

    /* Re-anchor after host call */
    base = ctx->regs_base + ctx->base_offset;
    pc = ctx->code_base + ctx->pc_idx;
    fuel = ctx->fuel;
    DISPATCH_TO(pc);
}

static uint32_t op_yield(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    ctx->yield_value = base[a];
    ctx->yield_reg = b;
    return trap_exit(ctx, pc + 1, base, fuel, STATUS_YIELDED);
}

static uint32_t op_ctx_push(OP_SIG) {
    uint8_t a = LUNARIA_INSN_A(*pc);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    if (LUNARIA_UNLIKELY(ctx->ctx_len >= ctx->ctx_cap)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOM);
    }
    ctx->ctx_stack[ctx->ctx_len++] = base[a];
    DISPATCH_NEXT();
}

static uint32_t op_ctx_pop(OP_SIG) {
    uint8_t a = LUNARIA_INSN_A(*pc);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || ctx->ctx_len == 0u)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = ctx->ctx_stack[--ctx->ctx_len];
    DISPATCH_NEXT();
}

static uint32_t op_arc_alloc(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    uint64_t ptr = 0u;
    uint32_t st = lunaria_rt_arc_alloc(ctx, base[b], &ptr);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        return trap_exit(ctx, pc, base, fuel, st);
    }
    base[a] = ptr;
    DISPATCH_NEXT();
}

static uint32_t op_rc_inc(OP_SIG) {
    uint8_t a = LUNARIA_INSN_A(*pc);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    lunaria_rt_rc_inc(ctx, base[a]);
    DISPATCH_NEXT();
}

static uint32_t op_rc_dec(OP_SIG) {
    uint8_t a = LUNARIA_INSN_A(*pc);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    lunaria_rt_rc_dec(ctx, base[a]);
    DISPATCH_NEXT();
}

static uint32_t op_weak_new(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    uint64_t key = 0u;
    uint32_t st = lunaria_rt_weak_new(ctx, base[b], &key);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        return trap_exit(ctx, pc, base, fuel, st);
    }
    base[a] = key;
    DISPATCH_NEXT();
}

static uint32_t op_weak_upgrade(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = lunaria_rt_weak_upgrade(ctx, base[b]);
    DISPATCH_NEXT();
}

static uint32_t op_arena_alloc(OP_SIG) {
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    uint64_t ptr = 0u;
    uint32_t st = lunaria_rt_arena_alloc(ctx, base[b], (uint64_t)c, &ptr);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        return trap_exit(ctx, pc, base, fuel, st);
    }
    base[a] = ptr;
    DISPATCH_NEXT();
}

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
    [32 ... 255]      = op_invalid
};

uint32_t lunaria_vm_run(VmContext *ctx) {
    if (LUNARIA_UNLIKELY(ctx == NULL || ctx->code_base == NULL || ctx->regs_base == NULL ||
                         ctx->pc_idx >= ctx->code_len || ctx->base_offset >= ctx->regs_cap)) {
        if (ctx != NULL) {
            ctx->status = STATUS_TRAP_OOB;
        }
        return STATUS_TRAP_OOB;
    }
    const uint32_t *pc = ctx->code_base + ctx->pc_idx;
    uint64_t *base = ctx->regs_base + ctx->base_offset;
    int32_t fuel = ctx->fuel;
    uint8_t op = LUNARIA_INSN_OP(*pc);
    return k_dispatch_table[op](ctx, pc, base, fuel);
}

#else /* Fallback: Computed Goto or Switch loop with MAX_CALL_DEPTH = 256 */

uint32_t lunaria_vm_run(VmContext *ctx) {
    if (LUNARIA_UNLIKELY(ctx == NULL || ctx->code_base == NULL || ctx->regs_base == NULL ||
                         ctx->pc_idx >= ctx->code_len || ctx->base_offset >= ctx->regs_cap)) {
        if (ctx != NULL) {
            ctx->status = STATUS_TRAP_OOB;
        }
        return STATUS_TRAP_OOB;
    }

    const uint32_t *pc = ctx->code_base + ctx->pc_idx;
    uint64_t *base = ctx->regs_base + ctx->base_offset;
    int32_t fuel = ctx->fuel;

#if LUNARIA_USE_COMPUTED_GOTO
    static const void *k_labels[OP_COUNT] = {
        &&L_OP_NOP, &&L_OP_HALT, &&L_OP_MOV, &&L_OP_LOAD_IMM,
        &&L_OP_LOAD_CONST, &&L_OP_ADD_I64, &&L_OP_SUB_I64, &&L_OP_MUL_I64,
        &&L_OP_DIV_I64, &&L_OP_ADD_F64, &&L_OP_SUB_F64, &&L_OP_MUL_F64,
        &&L_OP_DIV_F64, &&L_OP_CMP_EQ, &&L_OP_CMP_LT_I64, &&L_OP_CMP_LE_I64,
        &&L_OP_JMP, &&L_OP_JMP_IF, &&L_OP_JMP_IF_NOT, &&L_OP_JMP_BACK,
        &&L_OP_CALL, &&L_OP_RET, &&L_OP_CALL_HOST, &&L_OP_YIELD,
        &&L_OP_CTX_PUSH, &&L_OP_CTX_POP, &&L_OP_ARC_ALLOC, &&L_OP_RC_INC,
        &&L_OP_RC_DEC, &&L_OP_WEAK_NEW, &&L_OP_WEAK_UPGRADE, &&L_OP_ARENA_ALLOC
    };
#define NEXT_INSN()                                                             \
    do {                                                                        \
        if (LUNARIA_UNLIKELY(pc < ctx->code_base ||                             \
                             (uint64_t)(pc - ctx->code_base) >= ctx->code_len)) { \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);             \
        }                                                                       \
        uint8_t _op = LUNARIA_INSN_OP(*pc);                                     \
        if (LUNARIA_UNLIKELY(_op >= OP_COUNT)) {                                \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);             \
        }                                                                       \
        goto *k_labels[_op];                                                    \
    } while (0)
#define CASE(name) L_##name
    NEXT_INSN();
#else
#define NEXT_INSN() continue
#define CASE(name)  case name
    for (;;) {
        if (LUNARIA_UNLIKELY(pc < ctx->code_base ||
                             (uint64_t)(pc - ctx->code_base) >= ctx->code_len)) {
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
        }
        switch (LUNARIA_INSN_OP(*pc)) {
#endif

        CASE(OP_NOP):
            pc += 1;
            NEXT_INSN();

        CASE(OP_HALT):
            return trap_exit(ctx, pc + 1, base, fuel, STATUS_OK);

        CASE(OP_MOV): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn);
            uint8_t b = LUNARIA_INSN_B(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = base[b];
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_LOAD_IMM): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn);
            if (!reg_in_bounds(ctx, base, a)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = (uint64_t)(int64_t)LUNARIA_INSN_SD(insn);
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_LOAD_CONST): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn);
            uint16_t d = LUNARIA_INSN_D(insn);
            if (!reg_in_bounds(ctx, base, a) || (uint32_t)d >= ctx->consts_len) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = ctx->consts_base[d];
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_ADD_I64): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = base[b] + base[c];
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_SUB_I64): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = base[b] - base[c];
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_MUL_I64): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = base[b] * base[c];
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_DIV_I64): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            int64_t lhs = (int64_t)base[b];
            int64_t rhs = (int64_t)base[c];
            if (rhs == 0) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = (lhs == INT64_MIN && rhs == -1) ? (uint64_t)INT64_MIN : (uint64_t)(lhs / rhs);
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_ADD_F64): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = f64_to_bits(bits_to_f64(base[b]) + bits_to_f64(base[c]));
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_SUB_F64): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = f64_to_bits(bits_to_f64(base[b]) - bits_to_f64(base[c]));
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_MUL_F64): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = f64_to_bits(bits_to_f64(base[b]) * bits_to_f64(base[c]));
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_DIV_F64): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = f64_to_bits(bits_to_f64(base[b]) / bits_to_f64(base[c]));
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_CMP_EQ): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = (base[b] == base[c]) ? 1u : 0u;
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_CMP_LT_I64): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = ((int64_t)base[b] < (int64_t)base[c]) ? 1u : 0u;
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_CMP_LE_I64): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b) ||
                !reg_in_bounds(ctx, base, c)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = ((int64_t)base[b] <= (int64_t)base[c]) ? 1u : 0u;
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_JMP): {
            int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)LUNARIA_INSN_E(*pc);
            if (!pc_in_bounds(ctx, target)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            pc = ctx->code_base + target;
            NEXT_INSN();
        }

        CASE(OP_JMP_IF): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn);
            if (!reg_in_bounds(ctx, base, a)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            if (base[a] != 0u) {
                int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)LUNARIA_INSN_SD(insn);
                if (!pc_in_bounds(ctx, target)) {
                    return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
                }
                pc = ctx->code_base + target;
            } else {
                pc += 1;
            }
            NEXT_INSN();
        }

        CASE(OP_JMP_IF_NOT): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn);
            if (!reg_in_bounds(ctx, base, a)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            if (base[a] == 0u) {
                int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)LUNARIA_INSN_SD(insn);
                if (!pc_in_bounds(ctx, target)) {
                    return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
                }
                pc = ctx->code_base + target;
            } else {
                pc += 1;
            }
            NEXT_INSN();
        }

        CASE(OP_JMP_BACK): {
            fuel -= 1;
            if (fuel <= 0) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_FUEL);
            }
            int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)LUNARIA_INSN_E(*pc);
            if (!pc_in_bounds(ctx, target)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            pc = ctx->code_base + target;
            NEXT_INSN();
        }

        CASE(OP_CALL): {
            fuel -= 1;
            if (fuel <= 0) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_FUEL);
            }
            uint32_t insn = *pc;
            uint8_t win_off = LUNARIA_INSN_A(insn);
            uint8_t func_id = LUNARIA_INSN_B(insn);
            uint8_t ret_reg = LUNARIA_INSN_C(insn);
            if ((uint32_t)func_id >= ctx->func_table_len ||
                ctx->frame_count >= ctx->frames_cap ||
                ctx->frame_count >= MAX_CALL_DEPTH) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            FuncEntry entry = ctx->func_table[func_id];
            uint32_t old_base_offset = (uint32_t)(base - ctx->regs_base);
            uint64_t new_base_offset = (uint64_t)old_base_offset + (uint64_t)win_off;
            if (new_base_offset + (uint64_t)entry.max_stack_size > (uint64_t)ctx->regs_cap ||
                entry.entry_pc >= ctx->code_len) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            CallFrame *frame = &ctx->frames_base[ctx->frame_count++];
            frame->func_id = func_id;
            frame->base_offset = old_base_offset;
            frame->saved_pc = (uint32_t)((pc + 1) - ctx->code_base);
            frame->ret_reg = ret_reg;
            frame->_pad[0] = 0;
            frame->_pad[1] = 0;
            frame->_pad[2] = 0;
            ctx->base_offset = (uint32_t)new_base_offset;
            base = ctx->regs_base + ctx->base_offset;
            pc = ctx->code_base + entry.entry_pc;
            NEXT_INSN();
        }

        CASE(OP_RET): {
            uint8_t a = LUNARIA_INSN_A(*pc);
            if (!reg_in_bounds(ctx, base, a)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            uint64_t ret_val = base[a];
            if (ctx->frame_count == 0u) {
                base[0] = ret_val;
                return trap_exit(ctx, pc + 1, base, fuel, STATUS_OK);
            }
            CallFrame frame = ctx->frames_base[--ctx->frame_count];
            ctx->base_offset = frame.base_offset;
            base = ctx->regs_base + ctx->base_offset;
            if (!reg_in_bounds(ctx, base, frame.ret_reg)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[frame.ret_reg] = ret_val;
            pc = ctx->code_base + frame.saved_pc;
            NEXT_INSN();
        }

        CASE(OP_CALL_HOST): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn);
            uint16_t fn_id = LUNARIA_INSN_D(insn);
            if ((uint32_t)fn_id >= ctx->host_fns_len) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            ctx->pc_idx = (uint32_t)((pc + 1) - ctx->code_base);
            ctx->base_offset = (uint32_t)(base - ctx->regs_base);
            ctx->fuel = fuel;
            uint32_t status = ctx->host_fns[fn_id](ctx, ctx->base_offset + (uint32_t)a);
            if (status != STATUS_OK) {
                ctx->status = status;
                return status;
            }
            base = ctx->regs_base + ctx->base_offset;
            pc = ctx->code_base + ctx->pc_idx;
            fuel = ctx->fuel;
            NEXT_INSN();
        }

        CASE(OP_YIELD): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn);
            uint8_t b = LUNARIA_INSN_B(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            ctx->yield_value = base[a];
            ctx->yield_reg = b;
            return trap_exit(ctx, pc + 1, base, fuel, STATUS_YIELDED);
        }

        CASE(OP_CTX_PUSH): {
            uint8_t a = LUNARIA_INSN_A(*pc);
            if (!reg_in_bounds(ctx, base, a)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            if (ctx->ctx_len >= ctx->ctx_cap) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOM);
            }
            ctx->ctx_stack[ctx->ctx_len++] = base[a];
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_CTX_POP): {
            uint8_t a = LUNARIA_INSN_A(*pc);
            if (!reg_in_bounds(ctx, base, a) || ctx->ctx_len == 0u) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = ctx->ctx_stack[--ctx->ctx_len];
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_ARC_ALLOC): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            uint64_t ptr = 0u;
            uint32_t st = lunaria_rt_arc_alloc(ctx, base[b], &ptr);
            if (st != STATUS_OK) {
                return trap_exit(ctx, pc, base, fuel, st);
            }
            base[a] = ptr;
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_RC_INC): {
            uint8_t a = LUNARIA_INSN_A(*pc);
            if (!reg_in_bounds(ctx, base, a)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            lunaria_rt_rc_inc(ctx, base[a]);
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_RC_DEC): {
            uint8_t a = LUNARIA_INSN_A(*pc);
            if (!reg_in_bounds(ctx, base, a)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            lunaria_rt_rc_dec(ctx, base[a]);
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_WEAK_NEW): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            uint64_t key = 0u;
            uint32_t st = lunaria_rt_weak_new(ctx, base[b], &key);
            if (st != STATUS_OK) {
                return trap_exit(ctx, pc, base, fuel, st);
            }
            base[a] = key;
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_WEAK_UPGRADE): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            base[a] = lunaria_rt_weak_upgrade(ctx, base[b]);
            pc += 1;
            NEXT_INSN();
        }

        CASE(OP_ARENA_ALLOC): {
            uint32_t insn = *pc;
            uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
            if (!reg_in_bounds(ctx, base, a) || !reg_in_bounds(ctx, base, b)) {
                return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
            }
            uint64_t ptr = 0u;
            uint32_t st = lunaria_rt_arena_alloc(ctx, base[b], (uint64_t)c, &ptr);
            if (st != STATUS_OK) {
                return trap_exit(ctx, pc, base, fuel, st);
            }
            base[a] = ptr;
            pc += 1;
            NEXT_INSN();
        }

#if !LUNARIA_USE_COMPUTED_GOTO
        default:
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
        }
    }
#endif
}

#endif /* LUNARIA_USE_MUSTTAIL */
