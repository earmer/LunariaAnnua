/*
 * Shared opcode handler bodies for all dispatch backends (musttail, computed
 * goto, and switch).
 *
 * The including file must define:
 *   OP_BEGIN(op_enum, fn_name)
 *   OP_END()
 *   DISPATCH_TO(next_pc)
 *   DISPATCH_NEXT()
 */

#define TRAP(st)         return trap_exit(ctx, pc, base, fuel, (st))
#define REG_OK(r)        reg_in_bounds(ctx, base, (r))
#define CHECK_OOB(cond)  do { if (LUNARIA_UNLIKELY(!(cond))) TRAP(STATUS_TRAP_OOB); } while (0)
#define CONSUME_FUEL()   do { if (LUNARIA_UNLIKELY(--fuel <= 0)) TRAP(STATUS_TRAP_FUEL); } while (0)

#define JUMP_REL(off)                                                              \
    do {                                                                           \
        int64_t _target = (int64_t)(pc - ctx->code_base) + (int64_t)(off);         \
        CHECK_OOB(pc_in_bounds(ctx, _target));                                     \
        DISPATCH_TO(ctx->code_base + _target);                                     \
    } while (0)

#define OP_A_VOID(op_enum, fn_name, call)                                          \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint8_t a = LUNARIA_INSN_A(*pc);                                               \
    CHECK_OOB(REG_OK(a));                                                          \
    call(ctx, base[a]);                                                            \
    DISPATCH_NEXT();                                                               \
    OP_END()

#define OP_AB(op_enum, fn_name, expr)                                              \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);                    \
    CHECK_OOB(REG_OK(a) && REG_OK(b));                                             \
    base[a] = (expr);                                                              \
    DISPATCH_NEXT();                                                               \
    OP_END()

#define OP_AB_RT(op_enum, fn_name, rt_fn)                                          \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);                    \
    CHECK_OOB(REG_OK(a) && REG_OK(b));                                             \
    uint64_t out = 0u;                                                             \
    uint32_t st = rt_fn(ctx, base[b], &out);                                       \
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) TRAP(st);                               \
    base[a] = out;                                                                 \
    DISPATCH_NEXT();                                                               \
    OP_END()

#define OP_AD(op_enum, fn_name, check, expr)                                       \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    uint16_t d = LUNARIA_INSN_D(insn);                                             \
    CHECK_OOB(REG_OK(a) && (check));                                               \
    base[a] = (expr);                                                              \
    DISPATCH_NEXT();                                                               \
    OP_END()

#define BINOP_ABC(op_enum, fn_name, expr)                                          \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn); \
    CHECK_OOB(REG_OK(a) && REG_OK(b) && REG_OK(c));                                \
    base[a] = (expr);                                                              \
    DISPATCH_NEXT();                                                               \
    OP_END()

#define JMP_COND(op_enum, fn_name, cond)                                           \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    CHECK_OOB(REG_OK(a));                                                          \
    if (cond) JUMP_REL(LUNARIA_INSN_SD(insn));                                     \
    DISPATCH_NEXT();                                                               \
    OP_END()

OP_BEGIN(OP_NOP, op_nop)
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_HALT, op_halt)
    return trap_exit(ctx, pc + 1, base, fuel, STATUS_OK);
OP_END()

OP_AB(OP_MOV, op_mov, base[b])
OP_AD(OP_LOAD_IMM, op_load_imm, 1, (uint64_t)(int64_t)(int16_t)d)
OP_AD(OP_LOAD_CONST, op_load_const, (uint32_t)d < ctx->consts_len, ctx->consts_base[d])

BINOP_ABC(OP_ADD_I64, op_add_i64, base[b] + base[c])
BINOP_ABC(OP_SUB_I64, op_sub_i64, base[b] - base[c])
BINOP_ABC(OP_MUL_I64, op_mul_i64, base[b] * base[c])

OP_BEGIN(OP_DIV_I64, op_div_i64)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    CHECK_OOB(REG_OK(a) && REG_OK(b) && REG_OK(c) && base[c] != 0);
    int64_t lhs = (int64_t)base[b], rhs = (int64_t)base[c];
    base[a] = LUNARIA_UNLIKELY(lhs == INT64_MIN && rhs == -1) ? (uint64_t)INT64_MIN
                                                              : (uint64_t)(lhs / rhs);
    DISPATCH_NEXT();
OP_END()

BINOP_ABC(OP_ADD_F64, op_add_f64, f64_to_bits(bits_to_f64(base[b]) + bits_to_f64(base[c])))
BINOP_ABC(OP_SUB_F64, op_sub_f64, f64_to_bits(bits_to_f64(base[b]) - bits_to_f64(base[c])))
BINOP_ABC(OP_MUL_F64, op_mul_f64, f64_to_bits(bits_to_f64(base[b]) * bits_to_f64(base[c])))
BINOP_ABC(OP_DIV_F64, op_div_f64, f64_to_bits(bits_to_f64(base[b]) / bits_to_f64(base[c])))
BINOP_ABC(OP_CMP_EQ, op_cmp_eq, (base[b] == base[c]) ? 1u : 0u)
BINOP_ABC(OP_CMP_LT_I64, op_cmp_lt_i64, ((int64_t)base[b] < (int64_t)base[c]) ? 1u : 0u)
BINOP_ABC(OP_CMP_LE_I64, op_cmp_le_i64, ((int64_t)base[b] <= (int64_t)base[c]) ? 1u : 0u)

OP_BEGIN(OP_JMP, op_jmp)
    JUMP_REL(LUNARIA_INSN_E(*pc));
OP_END()

JMP_COND(OP_JMP_IF, op_jmp_if, base[a] != 0u)
JMP_COND(OP_JMP_IF_NOT, op_jmp_if_not, base[a] == 0u)

OP_BEGIN(OP_JMP_BACK, op_jmp_back)
    CONSUME_FUEL();
    JUMP_REL(LUNARIA_INSN_E(*pc));
OP_END()

OP_BEGIN(OP_CALL, op_call)
    CONSUME_FUEL();
    uint32_t insn = *pc;
    uint8_t win_off = LUNARIA_INSN_A(insn), func_id = LUNARIA_INSN_B(insn), ret_reg = LUNARIA_INSN_C(insn);
    CHECK_OOB((uint32_t)func_id < ctx->func_table_len &&
              ctx->frame_count < ctx->frames_cap &&
              ctx->frame_count < MAX_CALL_DEPTH);
    FuncEntry entry = ctx->func_table[func_id];
    uint32_t old_base_offset = (uint32_t)(base - ctx->regs_base);
    uint64_t new_base_offset = (uint64_t)old_base_offset + (uint64_t)win_off;
    CHECK_OOB(new_base_offset + (uint64_t)entry.max_stack_size <= (uint64_t)ctx->regs_cap &&
              entry.entry_pc < ctx->code_len);
    ctx->frames_base[ctx->frame_count++] = (CallFrame){
        func_id, old_base_offset, (uint32_t)((pc + 1) - ctx->code_base), ret_reg, {0}
    };
    /* Re-anchor register window */
    ctx->base_offset = (uint32_t)new_base_offset;
    base = ctx->regs_base + ctx->base_offset;
    DISPATCH_TO(ctx->code_base + entry.entry_pc);
OP_END()

OP_BEGIN(OP_RET, op_ret)
    uint8_t a = LUNARIA_INSN_A(*pc);
    CHECK_OOB(REG_OK(a));
    uint64_t ret_val = base[a];
    if (ctx->frame_count == 0u) {
        base[0] = ret_val;
        return trap_exit(ctx, pc + 1, base, fuel, STATUS_OK);
    }
    CallFrame frame = ctx->frames_base[--ctx->frame_count];
    /* Re-anchor register window */
    ctx->base_offset = frame.base_offset;
    base = ctx->regs_base + ctx->base_offset;
    CHECK_OOB(REG_OK(frame.ret_reg));
    base[frame.ret_reg] = ret_val;
    DISPATCH_TO(ctx->code_base + frame.saved_pc);
OP_END()

OP_BEGIN(OP_CALL_HOST, op_call_host)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint16_t fn_id = LUNARIA_INSN_D(insn);
    CHECK_OOB((uint32_t)fn_id < ctx->host_fns_len);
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
OP_END()

OP_BEGIN(OP_YIELD, op_yield)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);
    CHECK_OOB(REG_OK(a) && REG_OK(b));
    ctx->yield_value = base[a];
    ctx->yield_reg = b;
    return trap_exit(ctx, pc + 1, base, fuel, STATUS_YIELDED);
OP_END()

OP_BEGIN(OP_CTX_PUSH, op_ctx_push)
    uint8_t a = LUNARIA_INSN_A(*pc);
    CHECK_OOB(REG_OK(a));
    if (LUNARIA_UNLIKELY(ctx->ctx_len >= ctx->ctx_cap)) TRAP(STATUS_TRAP_OOM);
    ctx->ctx_stack[ctx->ctx_len++] = base[a];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_CTX_POP, op_ctx_pop)
    uint8_t a = LUNARIA_INSN_A(*pc);
    CHECK_OOB(REG_OK(a) && ctx->ctx_len != 0u);
    base[a] = ctx->ctx_stack[--ctx->ctx_len];
    DISPATCH_NEXT();
OP_END()

OP_AB_RT(OP_ARC_ALLOC, op_arc_alloc, lunaria_rt_arc_alloc)
OP_A_VOID(OP_RC_INC, op_rc_inc, lunaria_rt_rc_inc)
OP_A_VOID(OP_RC_DEC, op_rc_dec, lunaria_rt_rc_dec)
OP_AB_RT(OP_WEAK_NEW, op_weak_new, lunaria_rt_weak_new)
OP_AB(OP_WEAK_UPGRADE, op_weak_upgrade, lunaria_rt_weak_upgrade(ctx, base[b]))

OP_BEGIN(OP_ARENA_ALLOC, op_arena_alloc)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    CHECK_OOB(REG_OK(a) && REG_OK(b));
    uint64_t ptr = 0u;
    uint32_t st = lunaria_rt_arena_alloc(ctx, base[b], (uint64_t)c, &ptr);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) TRAP(st);
    base[a] = ptr;
    DISPATCH_NEXT();
OP_END()

#undef TRAP
#undef REG_OK
#undef CHECK_OOB
#undef CONSUME_FUEL
#undef JUMP_REL
#undef OP_A_VOID
#undef OP_AB
#undef OP_AB_RT
#undef BINOP_ABC
#undef OP_AD
#undef JMP_COND
