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

#define BINOP_ABC(op_enum, fn_name, expr)                                          \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    uint8_t b = LUNARIA_INSN_B(insn);                                              \
    uint8_t c = LUNARIA_INSN_C(insn);                                              \
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) ||                           \
                         !reg_in_bounds(regs_left, b) ||                           \
                         !reg_in_bounds(regs_left, c))) {                          \
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                    \
    }                                                                              \
    base[a] = (expr);                                                              \
    DISPATCH_NEXT();                                                               \
    OP_END()

#define JMP_COND(op_enum, fn_name, cond)                                           \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    int16_t d = LUNARIA_INSN_SD(insn);                                             \
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a))) {                          \
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                    \
    }                                                                              \
    if (cond) {                                                                    \
        int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)d;              \
        if (LUNARIA_UNLIKELY(!pc_in_bounds(ctx, target))) {                        \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                \
        }                                                                          \
        DISPATCH_TO(ctx->code_base + target);                                      \
    }                                                                              \
    DISPATCH_NEXT();                                                               \
    OP_END()

OP_BEGIN(OP_NOP, op_nop)
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_HALT, op_halt)
    (void)code_end;
    (void)regs_left;
    return trap_exit(ctx, pc + 1, base, fuel, STATUS_OK);
OP_END()

OP_BEGIN(OP_MOV, op_mov)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) || !reg_in_bounds(regs_left, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = base[b];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_MOV2, op_mov2)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(a + 1u >= regs_left || b + 1u >= regs_left)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = base[b];
    base[a + 1u] = base[b + 1u];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_LOAD_IMM, op_load_imm)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    int16_t d = LUNARIA_INSN_SD(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = (uint64_t)(int64_t)d;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_LOAD_CONST, op_load_const)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint16_t d = LUNARIA_INSN_D(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) || (uint32_t)d >= ctx->consts_len)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = ctx->consts_base[d];
    DISPATCH_NEXT();
OP_END()

BINOP_ABC(OP_ADD_I64, op_add_i64, base[b] + base[c])
BINOP_ABC(OP_SUB_I64, op_sub_i64, base[b] - base[c])
BINOP_ABC(OP_MUL_I64, op_mul_i64, base[b] * base[c])

OP_BEGIN(OP_ADD_I64_IMM, op_add_i64_imm)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(a >= regs_left || b >= regs_left)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = base[b] + (uint64_t)(int64_t)(int8_t)LUNARIA_INSN_C(insn);
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_DIV_I64, op_div_i64)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) || !reg_in_bounds(regs_left, b) ||
                         !reg_in_bounds(regs_left, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    int64_t lhs = (int64_t)base[b];
    int64_t rhs = (int64_t)base[c];
    if (LUNARIA_UNLIKELY(rhs == 0)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    if (LUNARIA_UNLIKELY(lhs == INT64_MIN && rhs == -1)) {
        base[a] = (uint64_t)INT64_MIN;
    } else {
        base[a] = (uint64_t)(lhs / rhs);
    }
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
    int32_t offset = LUNARIA_INSN_E(*pc);
    int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)offset;
    if (LUNARIA_UNLIKELY(!pc_in_bounds(ctx, target))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    DISPATCH_TO(ctx->code_base + target);
OP_END()

JMP_COND(OP_JMP_IF, op_jmp_if, base[a] != 0u)
JMP_COND(OP_JMP_IF_NOT, op_jmp_if_not, base[a] == 0u)

#define JMP_UNLESS_CMP(op_enum, fn_name, cmp)                                     \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    uint8_t b = LUNARIA_INSN_B(insn);                                              \
    const uint32_t *aux = pc + 1;                                                 \
    if (LUNARIA_UNLIKELY(aux >= code_end || a >= regs_left || b >= regs_left)) {    \
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                    \
    }                                                                              \
    const uint32_t *next = aux + 1;                                               \
    if (!(cmp)) {                                                                  \
        int64_t target = (int64_t)(aux - ctx->code_base) + LUNARIA_INSN_SD(*aux);  \
        if (LUNARIA_UNLIKELY(!pc_in_bounds(ctx, target))) {                        \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                \
        }                                                                          \
        next = ctx->code_base + target;                                            \
    }                                                                              \
    DISPATCH_TO(next);                                                             \
    OP_END()

JMP_UNLESS_CMP(OP_JMP_UNLESS_EQ, op_jmp_unless_eq, base[a] == base[b])
JMP_UNLESS_CMP(OP_JMP_UNLESS_LT_I64, op_jmp_unless_lt_i64, (int64_t)base[a] < (int64_t)base[b])
JMP_UNLESS_CMP(OP_JMP_UNLESS_LE_I64, op_jmp_unless_le_i64, (int64_t)base[a] <= (int64_t)base[b])

OP_BEGIN(OP_JMP_BACK, op_jmp_back)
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
OP_END()

#define LOOP_IF_CMP(op_enum, fn_name, b_limit, cmp)                              \
    OP_BEGIN(op_enum, fn_name)                                                     \
    fuel -= 1;                                                                    \
    if (LUNARIA_UNLIKELY(fuel <= 0)) {                                            \
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_FUEL);                   \
    }                                                                              \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    uint8_t b = LUNARIA_INSN_B(insn);                                              \
    if (LUNARIA_UNLIKELY(a >= regs_left || b >= (b_limit))) {                      \
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                    \
    }                                                                              \
    if (cmp) {                                                                    \
        uint8_t distance = LUNARIA_INSN_C(insn);                                   \
        if (LUNARIA_UNLIKELY(pc - ctx->code_base < distance)) {                    \
            return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);                \
        }                                                                          \
        DISPATCH_TO(pc - distance);                                               \
    }                                                                              \
    DISPATCH_NEXT();                                                               \
    OP_END()

LOOP_IF_CMP(OP_LOOP_IF_LT_I64, op_loop_if_lt_i64, regs_left, (int64_t)base[a] < (int64_t)base[b])
LOOP_IF_CMP(OP_LOOP_IF_LE_I64, op_loop_if_le_i64, regs_left, (int64_t)base[a] <= (int64_t)base[b])
LOOP_IF_CMP(OP_LOOP_IF_LT_I64_CONST, op_loop_if_lt_i64_const, ctx->consts_len,
            (int64_t)base[a] < (int64_t)ctx->consts_base[b])

OP_BEGIN(OP_CALL, op_call)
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
    if (LUNARIA_UNLIKELY((uint64_t)win_off + entry.max_stack_size > regs_left ||
                         entry.entry_pc >= ctx->code_len)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }

    CallFrame *frame = &ctx->frames_base[ctx->frame_count++];
    *frame = (CallFrame){
        .func_id = func_id,
        .base_offset = ctx->base_offset,
        .saved_pc = (uint32_t)((pc + 1) - ctx->code_base),
        .ret_reg = ret_reg
    };

    /* Re-anchor register window */
    ctx->base_offset += win_off;
    base = ctx->regs_base + ctx->base_offset;
    regs_left -= win_off;
    DISPATCH_TO(ctx->code_base + entry.entry_pc);
OP_END()

OP_BEGIN(OP_RET, op_ret)
    uint8_t a = LUNARIA_INSN_A(*pc);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a))) {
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
    if (LUNARIA_UNLIKELY((uint64_t)frame.base_offset + frame.ret_reg >= ctx->regs_cap)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    regs_left = ctx->regs_cap - frame.base_offset;
    base[frame.ret_reg] = ret_val;
    DISPATCH_TO(ctx->code_base + frame.saved_pc);
OP_END()

OP_BEGIN(OP_CALL_HOST, op_call_host)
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
    if (LUNARIA_UNLIKELY(ctx->pc_idx >= ctx->code_len || ctx->base_offset > ctx->regs_cap)) {
        ctx->status = STATUS_TRAP_OOB;
        return STATUS_TRAP_OOB;
    }
    code_end = ctx->code_base + ctx->code_len;
    regs_left = ctx->regs_cap - ctx->base_offset;
    base = ctx->regs_base + ctx->base_offset;
    pc = ctx->code_base + ctx->pc_idx;
    fuel = ctx->fuel;
    DISPATCH_TO(pc);
OP_END()

OP_BEGIN(OP_YIELD, op_yield)
    (void)code_end;
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) || !reg_in_bounds(regs_left, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    ctx->yield_value = base[a];
    ctx->yield_reg = b;
    return trap_exit(ctx, pc + 1, base, fuel, STATUS_YIELDED);
OP_END()

OP_BEGIN(OP_CTX_PUSH, op_ctx_push)
    uint8_t a = LUNARIA_INSN_A(*pc);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    if (LUNARIA_UNLIKELY(ctx->ctx_len >= ctx->ctx_cap)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOM);
    }
    ctx->ctx_stack[ctx->ctx_len++] = base[a];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_CTX_POP, op_ctx_pop)
    uint8_t a = LUNARIA_INSN_A(*pc);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) || ctx->ctx_len == 0u)) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = ctx->ctx_stack[--ctx->ctx_len];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARC_ALLOC, op_arc_alloc)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) || !reg_in_bounds(regs_left, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    uint64_t ptr = 0u;
    uint32_t st = lunaria_rt_arc_alloc(ctx, base[b], &ptr);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        return trap_exit(ctx, pc, base, fuel, st);
    }
    base[a] = ptr;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_RC_INC, op_rc_inc)
    uint8_t a = LUNARIA_INSN_A(*pc);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    lunaria_rt_rc_inc(ctx, base[a]);
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_RC_DEC, op_rc_dec)
    uint8_t a = LUNARIA_INSN_A(*pc);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    lunaria_rt_rc_dec(ctx, base[a]);
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_WEAK_NEW, op_weak_new)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) || !reg_in_bounds(regs_left, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    uint64_t key = 0u;
    uint32_t st = lunaria_rt_weak_new(ctx, base[b], &key);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        return trap_exit(ctx, pc, base, fuel, st);
    }
    base[a] = key;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_WEAK_UPGRADE, op_weak_upgrade)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) || !reg_in_bounds(regs_left, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    base[a] = lunaria_rt_weak_upgrade(ctx, base[b]);
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARENA_ALLOC, op_arena_alloc)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) || !reg_in_bounds(regs_left, b))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    uint64_t ptr = 0u;
    uint32_t st = lunaria_rt_arena_alloc(ctx, base[b], (uint64_t)c, &ptr);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        return trap_exit(ctx, pc, base, fuel, st);
    }
    base[a] = ptr;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_REM_I64, op_rem_i64)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(!reg_in_bounds(regs_left, a) || !reg_in_bounds(regs_left, b) ||
                         !reg_in_bounds(regs_left, c))) {
        return trap_exit(ctx, pc, base, fuel, STATUS_TRAP_OOB);
    }
    int64_t lhs = (int64_t)base[b];
    int64_t rhs = (int64_t)base[c];
    if (LUNARIA_UNLIKELY(rhs == 0)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    if (LUNARIA_UNLIKELY(lhs == INT64_MIN && rhs == -1)) {
        base[a] = 0;
    } else {
        base[a] = (uint64_t)(lhs % rhs);
    }
    DISPATCH_NEXT();
OP_END()

BINOP_ABC(OP_BIT_AND, op_bit_and, base[b] & base[c])
BINOP_ABC(OP_BIT_OR, op_bit_or, base[b] | base[c])
BINOP_ABC(OP_BIT_XOR, op_bit_xor, base[b] ^ base[c])
BINOP_ABC(OP_SHL, op_shl, base[b] << (base[c] & 63u))
BINOP_ABC(OP_SHR, op_shr, arithmetic_shr(base[b], base[c]))
BINOP_ABC(OP_SHR_U64, op_shr_u64, base[b] >> (base[c] & 63u))
BINOP_ABC(OP_CMP_LT_U64, op_cmp_lt_u64, base[b] < base[c])
BINOP_ABC(OP_CMP_LE_U64, op_cmp_le_u64, base[b] <= base[c])

#define UNSIGNED_DIV_OP(op_enum, fn_name, op)                                      \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn); \
    if (LUNARIA_UNLIKELY(a >= regs_left || b >= regs_left || c >= regs_left || base[c] == 0)) { \
        return trap_oob(ctx, pc, base, fuel);                                      \
    }                                                                              \
    base[a] = base[b] op base[c];                                                  \
    DISPATCH_NEXT();                                                               \
    OP_END()

UNSIGNED_DIV_OP(OP_DIV_U64, op_div_u64, /)
UNSIGNED_DIV_OP(OP_REM_U64, op_rem_u64, %)
#undef UNSIGNED_DIV_OP

#define FIELD_OP(op_enum, fn_name, accessor, transfer)                            \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                               \
    uint8_t b = LUNARIA_INSN_B(insn);                                               \
    if (LUNARIA_UNLIKELY(a >= regs_left || b >= regs_left)) {                       \
        return trap_oob(ctx, pc, base, fuel);                                      \
    }                                                                              \
    uint8_t *field = accessor(ctx, base[b], LUNARIA_INSN_C(insn));                  \
    if (LUNARIA_UNLIKELY(field == NULL)) {                                         \
        return trap_oob(ctx, pc, base, fuel);                                      \
    }                                                                              \
    transfer;                                                                      \
    DISPATCH_NEXT();                                                               \
    OP_END()

FIELD_OP(OP_LOAD_FIELD, op_load_field, lunaria_rt_field, memcpy(&base[a], field, sizeof(uint64_t)))
FIELD_OP(OP_STORE_FIELD, op_store_field, lunaria_rt_field, memcpy(field, &base[a], sizeof(uint64_t)))

FIELD_OP(OP_LOAD_ARENA_FIELD, op_load_arena_field, lunaria_rt_arena_field,
         memcpy(&base[a], field, sizeof(uint64_t)))
FIELD_OP(OP_STORE_ARENA_FIELD, op_store_arena_field, lunaria_rt_arena_field,
         memcpy(field, &base[a], sizeof(uint64_t)))

OP_BEGIN(OP_ARRAY_NEW, op_array_new)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), width = LUNARIA_INSN_B(insn);
    if (LUNARIA_UNLIKELY(a >= regs_left)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    uint32_t status = lunaria_rt_array_new(ctx, width, &base[a]);
    if (LUNARIA_UNLIKELY(status != STATUS_OK)) {
        return trap_exit(ctx, pc, base, fuel, status);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARRAY_PUSH, op_array_push)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), width = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(a >= regs_left || width == 0 || (unsigned)b + width > regs_left)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    uint64_t array = base[a];
    if (array == 0) {
        uint32_t status = lunaria_rt_array_new(ctx, width, &array);
        if (LUNARIA_UNLIKELY(status != STATUS_OK)) {
            return trap_exit(ctx, pc, base, fuel, status);
        }
    }
    uint32_t status = lunaria_rt_array_push(ctx, array, &base[b], width);
    if (LUNARIA_UNLIKELY(status != STATUS_OK)) {
        if (base[a] == 0) {
            lunaria_rt_rc_dec(ctx, array);
        }
        return trap_exit(ctx, pc, base, fuel, status);
    }
    base[a] = array;
    DISPATCH_NEXT();
OP_END()

#define ARRAY_ACCESS(op_enum, fn_name, transfer)                                  \
    OP_BEGIN(op_enum, fn_name)                                                     \
    if (LUNARIA_UNLIKELY(pc + 1 >= code_end)) {                                    \
        return trap_oob(ctx, pc, base, fuel);                                      \
    }                                                                              \
    uint32_t insn = *pc, aux = pc[1];                                               \
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);                      \
    uint8_t c = LUNARIA_INSN_C(insn), width = LUNARIA_INSN_A(aux);                  \
    uint8_t offset = LUNARIA_INSN_B(aux), slice = LUNARIA_INSN_C(aux) != 0;        \
    if (LUNARIA_UNLIKELY(width == 0 || (unsigned)a + width > regs_left ||           \
                         (unsigned)b + slice >= regs_left || c >= regs_left)) {   \
        return trap_oob(ctx, pc, base, fuel);                                      \
    }                                                                              \
    ArrayBuffer buffer;                                                           \
    uint32_t start, len;                                                           \
    if (LUNARIA_UNLIKELY(!array_view(ctx, &base[b], slice, &buffer, &start, &len) || \
                         base[c] >= len || (unsigned)offset + width > buffer.width)) { \
        return trap_oob(ctx, pc, base, fuel);                                      \
    }                                                                              \
    uint64_t *element = buffer.slots + (start + (size_t)base[c]) * buffer.width + offset; \
    transfer;                                                                      \
    DISPATCH_TO(pc + 2);                                                           \
    OP_END()

ARRAY_ACCESS(OP_ARRAY_LOAD, op_array_load, memcpy(&base[a], element, width * sizeof(uint64_t)))
ARRAY_ACCESS(OP_ARRAY_STORE, op_array_store, memcpy(element, &base[a], width * sizeof(uint64_t)))

OP_BEGIN(OP_ARRAY_LEN, op_array_len)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);
    unsigned slice = LUNARIA_INSN_C(insn) != 0;
    if (LUNARIA_UNLIKELY(a >= regs_left || (unsigned)b + slice >= regs_left)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    ArrayBuffer buffer;
    uint32_t start, len;
    if (LUNARIA_UNLIKELY(!array_view(ctx, &base[b], slice, &buffer, &start, &len))) {
        return trap_oob(ctx, pc, base, fuel);
    }
    base[a] = len;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARRAY_SLICE, op_array_slice)
    if (LUNARIA_UNLIKELY(pc + 1 >= code_end)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    uint8_t flags = LUNARIA_INSN_A(pc[1]);
    unsigned slice = flags & 1u, inclusive = flags & 2u, full = flags & 4u;
    if (LUNARIA_UNLIKELY((unsigned)a + 1 >= regs_left || (unsigned)b + slice >= regs_left ||
                        (!full && (unsigned)c + 1 >= regs_left))) {
        return trap_oob(ctx, pc, base, fuel);
    }
    ArrayBuffer buffer;
    uint32_t start, len;
    if (LUNARIA_UNLIKELY(!array_view(ctx, &base[b], slice, &buffer, &start, &len))) {
        return trap_oob(ctx, pc, base, fuel);
    }
    uint64_t lo = full ? 0 : base[c], hi = full ? len : base[c + 1u];
    if (LUNARIA_UNLIKELY(hi > len || (inclusive && hi == len))) {
        return trap_oob(ctx, pc, base, fuel);
    }
    hi += inclusive != 0;
    if (LUNARIA_UNLIKELY(lo > hi)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    base[a] = base[b];
    base[a + 1u] = ((lo + start) << 32) | (hi - lo);
    DISPATCH_TO(pc + 2);
OP_END()

OP_BEGIN(OP_LOAD_STR, op_load_str)
    uint32_t insn = *pc;
    unsigned a = LUNARIA_INSN_A(insn);
    if (LUNARIA_UNLIKELY(a + 1 >= regs_left)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    uint32_t status = lunaria_rt_load_str(ctx, LUNARIA_INSN_D(insn), &base[a]);
    if (LUNARIA_UNLIKELY(status != STATUS_OK)) {
        return trap_exit(ctx, pc, base, fuel, status);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_CMP_EQ_STR, op_cmp_eq_str)
    uint32_t insn = *pc;
    unsigned a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY(a >= regs_left || b + 1 >= regs_left || c + 1 >= regs_left)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    base[a] = lunaria_rt_str_eq(ctx, &base[b], &base[c]);
    DISPATCH_NEXT();
OP_END()

BINOP_ABC(OP_CMP_EQ_F64, op_cmp_eq_f64, bits_to_f64(base[b]) == bits_to_f64(base[c]))
BINOP_ABC(OP_CMP_LT_F64, op_cmp_lt_f64, bits_to_f64(base[b]) < bits_to_f64(base[c]))
BINOP_ABC(OP_CMP_LE_F64, op_cmp_le_f64, bits_to_f64(base[b]) <= bits_to_f64(base[c]))

OP_BEGIN(OP_MAP_FIND, op_map_find)
    if (LUNARIA_UNLIKELY(pc + 1 >= code_end)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    uint32_t insn = *pc;
    unsigned a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    unsigned str_key = LUNARIA_INSN_A(pc[1]) != 0;
    if (LUNARIA_UNLIKELY(a >= regs_left || b >= regs_left || c + str_key >= regs_left)) {
        return trap_oob(ctx, pc, base, fuel);
    }
    ArrayBuffer buffer;
    uint32_t start, len;
    if (LUNARIA_UNLIKELY(!array_view(ctx, &base[b], 0, &buffer, &start, &len) ||
                         (len && buffer.width <= 1 + str_key))) {
        return trap_oob(ctx, pc, base, fuel);
    }
    uint64_t result = UINT64_MAX;
    /* shortcut: linear key lookup, use a hash index when maps need to scale. */
    for (uint32_t i = 0; i < len; i++) {
        const uint64_t *entry = buffer.slots + (size_t)i * buffer.width;
        if (str_key ? lunaria_rt_str_eq(ctx, entry, &base[c]) : *entry == base[c]) {
            result = i;
            break;
        }
    }
    base[a] = result;
    DISPATCH_TO(pc + 2);
OP_END()

#undef ARRAY_ACCESS
#undef FIELD_OP
#undef BINOP_ABC
#undef JMP_COND
#undef JMP_UNLESS_CMP
#undef LOOP_IF_CMP
