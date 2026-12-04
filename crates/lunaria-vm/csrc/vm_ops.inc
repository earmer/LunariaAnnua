/*
 * Shared opcode handler bodies for all dispatch backends (musttail and switch).
 *
 * The including file must define:
 *   OP_BEGIN(op_enum, fn_name)
 *   OP_END()
 *   DISPATCH_TO(next_pc)
 *   DISPATCH_NEXT()
 *   TRAP_OOB()
 *   TRAP_EXIT(st)
 */

#if LUNARIA_FAST_PATH
#define REG_CHECK(cond) ((void)0)
#define CODE_END_PTR    (ctx->code_base + ctx->code_len)
#define UNUSED_FAST_VARS() do { (void)table; (void)fp; } while (0)
#else
#define REG_CHECK(cond) do { if (LUNARIA_UNLIKELY(cond)) { TRAP_OOB(); } } while (0)
#define CODE_END_PTR    (code_end)
#define UNUSED_FAST_VARS() do { (void)code_end; (void)regs_left; } while (0)
#endif

#define BINOP_ABC(op_enum, fn_name, expr)                                          \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    uint8_t b = LUNARIA_INSN_B(insn);                                              \
    uint8_t c = LUNARIA_INSN_C(insn);                                              \
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);                 \
    base[a] = (expr);                                                              \
    DISPATCH_NEXT();                                                               \
    OP_END()

#define JMP_COND(op_enum, fn_name, cond)                                           \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    int16_t d = LUNARIA_INSN_SD(insn);                                             \
    REG_CHECK(a >= regs_left);                                                     \
    if (cond) {                                                                    \
        int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)d;              \
        if (LUNARIA_UNLIKELY(!pc_in_bounds(ctx, target))) {                        \
            TRAP_OOB();                                                            \
        }                                                                          \
        DISPATCH_TO(ctx->code_base + target);                                      \
    }                                                                              \
    DISPATCH_NEXT();                                                               \
    OP_END()

#define JMP_UNLESS_CMP(op_enum, fn_name, cmp)                                      \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    uint8_t b = LUNARIA_INSN_B(insn);                                              \
    const uint32_t *aux = pc + 1;                                                  \
    REG_CHECK(a >= regs_left || b >= regs_left);                                   \
    if (LUNARIA_UNLIKELY(aux >= CODE_END_PTR)) {                                   \
        TRAP_OOB();                                                                \
    }                                                                              \
    const uint32_t *next = aux + 1;                                                \
    if (!(cmp)) {                                                                  \
        int64_t target = (int64_t)(aux - ctx->code_base) + LUNARIA_INSN_SD(*aux);  \
        if (LUNARIA_UNLIKELY(!pc_in_bounds(ctx, target))) {                        \
            TRAP_OOB();                                                            \
        }                                                                          \
        next = ctx->code_base + target;                                            \
    }                                                                              \
    DISPATCH_TO(next);                                                             \
    OP_END()

#define JMP_UNLESS_IMM(op_enum, fn_name, cmp)                                      \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    int8_t imm = (int8_t)LUNARIA_INSN_B(insn);                                     \
    uint8_t off = LUNARIA_INSN_C(insn);                                            \
    REG_CHECK(a >= regs_left);                                                     \
    if (!(cmp)) {                                                                  \
        if (LUNARIA_UNLIKELY(off == 0u || (size_t)(CODE_END_PTR - pc) <= off)) {   \
            TRAP_OOB();                                                            \
        }                                                                          \
        DISPATCH_TO(pc + off);                                                     \
    }                                                                              \
    DISPATCH_NEXT();                                                               \
    OP_END()

#define CHARGE_FUEL(cost)                                                          \
    do {                                                                           \
        uint64_t _c = (uint64_t)(cost);                                            \
        if (LUNARIA_UNLIKELY(fuel < _c)) {                                         \
            fuel = 0u;                                                             \
            TRAP_EXIT(STATUS_TRAP_FUEL);                                           \
        }                                                                          \
        fuel -= _c;                                                                \
    } while (0)

#define LOOP_IF_CMP(op_enum, fn_name, cmp)                                         \
    OP_BEGIN(op_enum, fn_name)                                                     \
    uint32_t insn = *pc;                                                           \
    uint8_t distance = LUNARIA_INSN_C(insn);                                       \
    CHARGE_FUEL(distance > 0u ? (uint64_t)distance : 1u);                          \
    uint8_t a = LUNARIA_INSN_A(insn);                                              \
    uint8_t b = LUNARIA_INSN_B(insn);                                              \
    REG_CHECK(a >= regs_left || b >= regs_left);                                   \
    if (cmp) {                                                                     \
        if (LUNARIA_UNLIKELY((size_t)(pc - ctx->code_base) < distance)) {          \
            TRAP_OOB();                                                            \
        }                                                                          \
        DISPATCH_TO(pc - distance);                                                \
    }                                                                              \
    DISPATCH_NEXT();                                                               \
    OP_END()

#define DECODE_DROP_MASKS(has_aux, arc_out, str_out, next_pc_out)                   \
    uint64_t arc_out = 0u, str_out = 0u;                                            \
    const uint32_t *next_pc_out = pc + 1;                                           \
    if (has_aux) {                                                                  \
        if (LUNARIA_UNLIKELY(pc + 1 >= CODE_END_PTR)) { TRAP_OOB(); }               \
        uint32_t aux_ = pc[1];                                                      \
        uint16_t aci_ = (uint16_t)(aux_ & 0xFFFFu), sci_ = (uint16_t)(aux_ >> 16);  \
        if (aci_ != DROP_MASK_NONE) {                                               \
            if (LUNARIA_UNLIKELY(aci_ >= ctx->consts_len)) { TRAP_OOB(); }          \
            arc_out = ctx->consts_base[aci_];                                       \
        }                                                                           \
        if (sci_ != DROP_MASK_NONE) {                                               \
            if (LUNARIA_UNLIKELY(sci_ >= ctx->consts_len)) { TRAP_OOB(); }          \
            str_out = ctx->consts_base[sci_];                                       \
        }                                                                           \
        next_pc_out = pc + 2;                                                       \
    }

OP_BEGIN(OP_NOP, op_nop)
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_HALT, op_halt)
    UNUSED_FAST_VARS();
    pc += 1;
    TRAP_EXIT(STATUS_OK);
OP_END()

OP_BEGIN(OP_MOV, op_mov)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    base[a] = base[b];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_MOV2, op_mov2)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    REG_CHECK(a + 1u >= regs_left || b + 1u >= regs_left);
    uint64_t v0 = base[b];
    uint64_t v1 = base[b + 1u];
    base[a] = v0;
    base[a + 1u] = v1;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_LOAD_IMM, op_load_imm)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    int16_t d = LUNARIA_INSN_SD(insn);
    REG_CHECK(a >= regs_left);
    base[a] = (uint64_t)(int64_t)d;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_LOAD_CONST, op_load_const)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint16_t d = LUNARIA_INSN_D(insn);
    REG_CHECK(a >= regs_left);
    if (LUNARIA_UNLIKELY((uint32_t)d >= ctx->consts_len)) {
        TRAP_OOB();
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
    REG_CHECK(a >= regs_left || b >= regs_left);
    base[a] = base[b] + (uint64_t)(int64_t)(int8_t)LUNARIA_INSN_C(insn);
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_DIV_I64, op_div_i64)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    int64_t lhs = (int64_t)base[b];
    int64_t rhs = (int64_t)base[c];
    if (LUNARIA_UNLIKELY(rhs == 0)) {
        TRAP_OOB();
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
        TRAP_OOB();
    }
    DISPATCH_TO(ctx->code_base + target);
OP_END()

JMP_COND(OP_JMP_IF, op_jmp_if, base[a] != 0u)
JMP_COND(OP_JMP_IF_NOT, op_jmp_if_not, base[a] == 0u)

JMP_UNLESS_CMP(OP_JMP_UNLESS_EQ, op_jmp_unless_eq, base[a] == base[b])
JMP_UNLESS_CMP(OP_JMP_UNLESS_LT_I64, op_jmp_unless_lt_i64, (int64_t)base[a] < (int64_t)base[b])
JMP_UNLESS_CMP(OP_JMP_UNLESS_LE_I64, op_jmp_unless_le_i64, (int64_t)base[a] <= (int64_t)base[b])

OP_BEGIN(OP_JMP_BACK, op_jmp_back)
    int32_t offset = LUNARIA_INSN_E(*pc);
    uint64_t loop_cost = (offset < 0) ? (uint64_t)(-(int64_t)offset) : 1u;
    CHARGE_FUEL(loop_cost);
    int64_t target = (int64_t)(pc - ctx->code_base) + (int64_t)offset;
    if (LUNARIA_UNLIKELY(!pc_in_bounds(ctx, target))) {
        TRAP_OOB();
    }
    DISPATCH_TO(ctx->code_base + target);
OP_END()

LOOP_IF_CMP(OP_LOOP_IF_LT_I64, op_loop_if_lt_i64, (int64_t)base[a] < (int64_t)base[b])
LOOP_IF_CMP(OP_LOOP_IF_LE_I64, op_loop_if_le_i64, (int64_t)base[a] <= (int64_t)base[b])

OP_BEGIN(OP_LOOP_IF_LT_I64_CONST, op_loop_if_lt_i64_const)
    uint32_t insn = *pc;
    uint8_t distance = LUNARIA_INSN_C(insn);
    CHARGE_FUEL(distance > 0u ? (uint64_t)distance : 1u);
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    REG_CHECK(a >= regs_left);
    if (LUNARIA_UNLIKELY(b >= ctx->consts_len)) {
        TRAP_OOB();
    }
    if ((int64_t)base[a] < (int64_t)ctx->consts_base[b]) {
        if (LUNARIA_UNLIKELY((size_t)(pc - ctx->code_base) < distance)) {
            TRAP_OOB();
        }
        DISPATCH_TO(pc - distance);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_CALL, op_call)
    CHARGE_FUEL(FUEL_COST_CALL);
    uint32_t insn = *pc;
    uint8_t win_off = LUNARIA_INSN_A(insn);
    uint8_t func_id = LUNARIA_INSN_B(insn);
#if LUNARIA_FAST_PATH
    size_t frame_depth = (size_t)(fp - ctx->frames_base);
    size_t regs_rem = (size_t)((ctx->regs_base + ctx->regs_cap) - base);
    if (LUNARIA_UNLIKELY((uint32_t)func_id >= ctx->func_table_len ||
                         frame_depth >= ctx->frames_cap ||
                         frame_depth >= MAX_CALL_DEPTH)) {
        TRAP_OOB();
    }
    FuncEntry entry = ctx->func_table[func_id];
    if (LUNARIA_UNLIKELY((uint64_t)win_off + entry.max_stack_size > regs_rem ||
                         entry.entry_pc >= ctx->code_len)) {
        TRAP_OOB();
    }
    if (LUNARIA_UNLIKELY((uint64_t)win_off + FAST_PATH_REG_WINDOW > regs_rem)) {
        return op_call_fallback_checked(ctx, pc + 1, base, fuel, fp, win_off, entry.entry_pc);
    }
    fp->fast.ret_pc = pc + 1;
    fp->fast.caller_base = base;
    fp += 1;
    base += win_off;
    DISPATCH_TO(ctx->code_base + entry.entry_pc);
#else
    uint8_t ret_reg = LUNARIA_INSN_C(insn);
    if (LUNARIA_UNLIKELY((uint32_t)func_id >= ctx->func_table_len ||
                         ctx->frame_count >= ctx->frames_cap ||
                         ctx->frame_count >= MAX_CALL_DEPTH)) {
        TRAP_OOB();
    }
    FuncEntry entry = ctx->func_table[func_id];
    if (LUNARIA_UNLIKELY((uint64_t)win_off + entry.max_stack_size > regs_left ||
                         entry.entry_pc >= ctx->code_len)) {
        TRAP_OOB();
    }
    ctx->frames_base[ctx->frame_count++].call = (CallFrame){
        .func_id = func_id,
        .base_offset = ctx->base_offset,
        .saved_pc = (uint32_t)((pc + 1) - ctx->code_base),
        .ret_reg = ret_reg,
        ._pad = {0, 0, 0},
    };
    ctx->base_offset += win_off;
    base = ctx->regs_base + ctx->base_offset;
    regs_left -= win_off;
    DISPATCH_TO(ctx->code_base + entry.entry_pc);
#endif
OP_END()

OP_BEGIN(OP_RET, op_ret)
    uint8_t a = LUNARIA_INSN_A(*pc);
    REG_CHECK(a >= regs_left);
    uint64_t ret_val = base[a];
#if LUNARIA_FAST_PATH
    if (LUNARIA_UNLIKELY(fp == ctx->frames_base)) {
        base[0] = ret_val;
        pc += 1;
        TRAP_EXIT(STATUS_OK);
    }
    fp -= 1;
    const uint32_t *ret_pc = fp->fast.ret_pc;
    base = fp->fast.caller_base;
    if (LUNARIA_UNLIKELY(ret_pc <= ctx->code_base || ret_pc > CODE_END_PTR)) {
        TRAP_OOB();
    }
    base[LUNARIA_INSN_C(ret_pc[-1])] = ret_val;
    DISPATCH_TO(ret_pc);
#else
    if (LUNARIA_UNLIKELY(ctx->frame_count == 0u)) {
        base[0] = ret_val;
        pc += 1;
        TRAP_EXIT(STATUS_OK);
    }
    CallFrame frame = ctx->frames_base[--ctx->frame_count].call;
    ctx->base_offset = frame.base_offset;
    base = ctx->regs_base + ctx->base_offset;
    if (LUNARIA_UNLIKELY((uint64_t)frame.base_offset + frame.ret_reg >= ctx->regs_cap)) {
        TRAP_OOB();
    }
    regs_left = ctx->regs_cap - frame.base_offset;
    base[frame.ret_reg] = ret_val;
    DISPATCH_TO(ctx->code_base + frame.saved_pc);
#endif
OP_END()

OP_BEGIN(OP_CALL_HOST, op_call_host)
    CHARGE_FUEL(FUEL_COST_CALL_HOST);
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint16_t fn_id = LUNARIA_INSN_D(insn);
    if (LUNARIA_UNLIKELY((uint32_t)fn_id >= ctx->host_fns_len)) {
        TRAP_OOB();
    }
    /* Save indices before host call (Re-anchoring Rule) */
    ctx->pc_idx = (uint32_t)((pc + 1) - ctx->code_base);
    ctx->base_offset = (uint32_t)(base - ctx->regs_base);
    ctx->fuel = fuel;
#if LUNARIA_FAST_PATH
    if (LUNARIA_UNLIKELY(fp != ctx->frames_base)) {
        sync_fast_to_call_frames(ctx, fp);
    } else {
        ctx->frame_count = 0u;
    }
#endif

    uint32_t status = ctx->host_fns[fn_id](ctx, ctx->base_offset + (uint32_t)a);
    if (LUNARIA_UNLIKELY(status != STATUS_OK)) {
        uint32_t final_status = (status == STATUS_YIELDED) ? STATUS_TRAP_OOB : status;
        ctx->pc_idx = (uint32_t)(pc - ctx->code_base);
        ctx->status = final_status;
        return final_status;
    }

    /* Re-anchor after host call */
    if (LUNARIA_UNLIKELY(ctx->pc_idx >= ctx->code_len ||
                         ctx->base_offset > ctx->regs_cap ||
                         ctx->frame_count > ctx->frames_cap)) {
        ctx->status = STATUS_TRAP_OOB;
        return STATUS_TRAP_OOB;
    }
#if LUNARIA_FAST_PATH
    if (LUNARIA_UNLIKELY(ctx->regs_cap < FAST_PATH_REG_WINDOW ||
                         ctx->base_offset > ctx->regs_cap - FAST_PATH_REG_WINDOW)) {
        return lunaria_vm_run_checked(ctx);
    }
    fp = (ctx->frame_count != 0u) ? rebuild_fast_from_call_frames(ctx) : ctx->frames_base;
#else
    code_end = ctx->code_base + ctx->code_len;
    regs_left = ctx->regs_cap - ctx->base_offset;
#endif
    base = ctx->regs_base + ctx->base_offset;
    pc = ctx->code_base + ctx->pc_idx;
    fuel = ctx->fuel;
    DISPATCH_TO(pc);
OP_END()

OP_BEGIN(OP_YIELD, op_yield)
    UNUSED_FAST_VARS();
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    ctx->yield_value = base[a];
    ctx->yield_reg = b;
    pc += 1;
    TRAP_EXIT(STATUS_YIELDED);
OP_END()

OP_BEGIN(OP_CTX_PUSH, op_ctx_push)
    uint8_t a = LUNARIA_INSN_A(*pc);
    REG_CHECK(a >= regs_left);
    if (LUNARIA_UNLIKELY(ctx->ctx_len >= ctx->ctx_cap)) {
        TRAP_EXIT(STATUS_TRAP_OOM);
    }
    ctx->ctx_stack[ctx->ctx_len++] = base[a];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_CTX_POP, op_ctx_pop)
    uint8_t a = LUNARIA_INSN_A(*pc);
    REG_CHECK(a >= regs_left);
    if (LUNARIA_UNLIKELY(ctx->ctx_len == 0u)) {
        TRAP_OOB();
    }
    base[a] = ctx->ctx_stack[--ctx->ctx_len];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARC_ALLOC, op_arc_alloc)
    CHARGE_FUEL(FUEL_COST_ARC_ALLOC);
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    DECODE_DROP_MASKS(c != 0u, arc_mask, str_mask, next_pc);
    uint64_t ptr = 0u;
    uint32_t st = lunaria_rt_arc_alloc(ctx, base[b], arc_mask, str_mask, &ptr);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        TRAP_EXIT(st);
    }
    base[a] = ptr;
    DISPATCH_TO(next_pc);
OP_END()

OP_BEGIN(OP_WEAK_NEW, op_weak_new)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    uint64_t key = 0u;
    uint32_t st = lunaria_rt_weak_new(ctx, base[b], &key);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        TRAP_EXIT(st);
    }
    base[a] = key;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_WEAK_UPGRADE, op_weak_upgrade)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    base[a] = lunaria_rt_weak_upgrade(ctx, base[b]);
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARENA_ALLOC, op_arena_alloc)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    uint64_t size = base[b];
    uint64_t ptr = 0u;
    if (LUNARIA_LIKELY(arena_try_alloc_fast(ctx->frame_arena, size, c, &ptr))) {
        base[a] = ptr;
        DISPATCH_NEXT();
    }
    uint32_t st = lunaria_rt_arena_alloc(ctx, size, (uint64_t)c, &ptr);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        TRAP_EXIT(st);
    }
    base[a] = ptr;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_REM_I64, op_rem_i64)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn);
    uint8_t b = LUNARIA_INSN_B(insn);
    uint8_t c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    int64_t lhs = (int64_t)base[b];
    int64_t rhs = (int64_t)base[c];
    if (LUNARIA_UNLIKELY(rhs == 0)) {
        TRAP_OOB();
    }
    if (LUNARIA_UNLIKELY(lhs == INT64_MIN && rhs == -1)) {
        base[a] = 0u;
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
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);                 \
    if (LUNARIA_UNLIKELY(base[c] == 0u)) {                                         \
        TRAP_OOB();                                                                \
    }                                                                              \
    base[a] = base[b] op base[c];                                                  \
    DISPATCH_NEXT();                                                               \
    OP_END()

UNSIGNED_DIV_OP(OP_DIV_U64, op_div_u64, /)
UNSIGNED_DIV_OP(OP_REM_U64, op_rem_u64, %)
#undef UNSIGNED_DIV_OP

OP_BEGIN(OP_LOAD_FIELD, op_load_field)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), slot = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    if (LUNARIA_UNLIKELY(base[b] == 0u)) {
        TRAP_OOB();
    }
    const ArcBytes *obj = (const ArcBytes *)(uintptr_t)base[b];
    size_t off = (size_t)slot * sizeof(uint64_t);
    if (LUNARIA_UNLIKELY(!is_arc_bytes_kind(obj->header.kind) ||
                         off + sizeof(uint64_t) > obj->byte_len)) {
        TRAP_OOB();
    }
    memcpy(&base[a], (const uint8_t *)(obj + 1) + off, sizeof(uint64_t));
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_STORE_FIELD, op_store_field)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), slot = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    if (LUNARIA_UNLIKELY(base[b] == 0u)) {
        TRAP_OOB();
    }
    ArcBytes *obj = (ArcBytes *)(uintptr_t)base[b];
    size_t off = (size_t)slot * sizeof(uint64_t);
    if (LUNARIA_UNLIKELY(!is_arc_bytes_kind(obj->header.kind) ||
                         off + sizeof(uint64_t) > obj->byte_len)) {
        TRAP_OOB();
    }
    memcpy((uint8_t *)(obj + 1) + off, &base[a], sizeof(uint64_t));
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARRAY_NEW, op_array_new)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), width = LUNARIA_INSN_B(insn), has_aux = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left);
    DECODE_DROP_MASKS(has_aux != 0u, arc_mask, str_mask, next_pc);
    uint32_t status = lunaria_rt_array_new(ctx, width, arc_mask, str_mask, &base[a]);
    if (LUNARIA_UNLIKELY(status != STATUS_OK)) {
        TRAP_EXIT(status);
    }
    DISPATCH_TO(next_pc);
OP_END()

OP_BEGIN(OP_ARRAY_PUSH, op_array_push)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), width = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || (unsigned)b + width > regs_left);
    if (LUNARIA_UNLIKELY(width == 0u)) {
        TRAP_OOB();
    }
    uint64_t array = base[a];
    if (array == 0u) {
        uint32_t status = lunaria_rt_array_new(ctx, width, 0u, 0u, &array);
        if (LUNARIA_UNLIKELY(status != STATUS_OK)) {
            TRAP_EXIT(status);
        }
    }
    uint32_t status = lunaria_rt_array_push(ctx, array, &base[b], width);
    if (LUNARIA_UNLIKELY(status != STATUS_OK)) {
        if (base[a] == 0u) {
            lunaria_rt_arc_drop(ctx, (ArcHeader *)(uintptr_t)array);
        }
        TRAP_EXIT(status);
    }
    base[a] = array;
    DISPATCH_NEXT();
OP_END()

#define ARRAY_ACCESS(op_enum, fn_name, allow_map, transfer)                        \
    OP_BEGIN(op_enum, fn_name)                                                     \
    if (LUNARIA_UNLIKELY(pc + 1 >= CODE_END_PTR)) {                                \
        TRAP_OOB();                                                                \
    }                                                                              \
    uint32_t insn = *pc, aux = pc[1];                                              \
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);                    \
    uint8_t c = LUNARIA_INSN_C(insn), width = LUNARIA_INSN_A(aux);                 \
    uint8_t offset = LUNARIA_INSN_B(aux), slice = LUNARIA_INSN_C(aux) != 0;        \
    REG_CHECK((unsigned)a + width > regs_left || (unsigned)b + slice >= regs_left || c >= regs_left); \
    if (LUNARIA_UNLIKELY(width == 0u)) {                                           \
        TRAP_OOB();                                                                \
    }                                                                              \
    if ((allow_map) && !slice && base[b] != 0u &&                                  \
        ((const ArcHeader *)(uintptr_t)base[b])->kind == ARC_KIND_MAP) {           \
        const ArcMap *m = (const ArcMap *)(uintptr_t)base[b];                      \
        uint64_t cap = (m->ctrl != NULL) ? ((uint64_t)m->cap_mask + 1u) : 0u;      \
        if (LUNARIA_UNLIKELY(m->ctrl == NULL || base[c] >= cap ||                  \
                             (m->ctrl[base[c]] & MAP_CTRL_OCCUPIED_BIT) == 0u ||   \
                             (unsigned)offset + width > m->entry_stride)) {        \
            TRAP_OOB();                                                            \
        }                                                                          \
        uint64_t *element = m->entries + (size_t)base[c] * m->entry_stride + offset; \
        transfer;                                                                  \
        DISPATCH_TO(pc + 2);                                                       \
    }                                                                              \
    ArrayBuffer buffer;                                                            \
    uint32_t start, len;                                                           \
    if (LUNARIA_UNLIKELY(!array_view(ctx, &base[b], slice, &buffer, &start, &len) || \
                         base[c] >= len || (unsigned)offset + width > buffer.width)) { \
        TRAP_OOB();                                                                \
    }                                                                              \
    uint64_t *element = buffer.slots + (start + (size_t)base[c]) * buffer.width + offset; \
    transfer;                                                                      \
    DISPATCH_TO(pc + 2);                                                           \
    OP_END()

ARRAY_ACCESS(OP_ARRAY_LOAD, op_array_load, 1, memcpy(&base[a], element, width * sizeof(uint64_t)))
ARRAY_ACCESS(OP_ARRAY_STORE, op_array_store, 0, memcpy(element, &base[a], width * sizeof(uint64_t)))

OP_BEGIN(OP_ARRAY_LEN, op_array_len)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);
    unsigned slice = LUNARIA_INSN_C(insn) != 0;
    REG_CHECK(a >= regs_left || (unsigned)b + slice >= regs_left);
    if (!slice && base[b] != 0u &&
        ((const ArcHeader *)(uintptr_t)base[b])->kind == ARC_KIND_MAP) {
        base[a] = ((const ArcMap *)(uintptr_t)base[b])->len;
        DISPATCH_NEXT();
    }
    ArrayBuffer buffer;
    uint32_t start, len;
    if (LUNARIA_UNLIKELY(!array_view(ctx, &base[b], slice, &buffer, &start, &len))) {
        TRAP_OOB();
    }
    base[a] = len;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARRAY_SLICE, op_array_slice)
    if (LUNARIA_UNLIKELY(pc + 1 >= CODE_END_PTR)) {
        TRAP_OOB();
    }
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    uint8_t flags = LUNARIA_INSN_A(pc[1]);
    unsigned slice = flags & 1u, inclusive = flags & 2u, full = flags & 4u;
    REG_CHECK((unsigned)a + 1 >= regs_left || (unsigned)b + slice >= regs_left ||
              (!full && (unsigned)c + 1 >= regs_left));
    ArrayBuffer buffer;
    uint32_t start, len;
    if (LUNARIA_UNLIKELY(!array_view(ctx, &base[b], slice, &buffer, &start, &len))) {
        TRAP_OOB();
    }
    uint64_t lo = full ? 0u : base[c], hi = full ? len : base[c + 1u];
    if (LUNARIA_UNLIKELY(hi > len || (inclusive && hi == len))) {
        TRAP_OOB();
    }
    hi += inclusive != 0u;
    if (LUNARIA_UNLIKELY(lo > hi)) {
        TRAP_OOB();
    }
    base[a] = base[b];
    base[a + 1u] = ((lo + start) << 32) | (hi - lo);
    DISPATCH_TO(pc + 2);
OP_END()

OP_BEGIN(OP_LOAD_STR, op_load_str)
    uint32_t insn = *pc;
    unsigned a = LUNARIA_INSN_A(insn);
    REG_CHECK(a + 1u >= regs_left);
    uint32_t status = lunaria_rt_load_str(ctx, LUNARIA_INSN_D(insn), &base[a]);
    if (LUNARIA_UNLIKELY(status != STATUS_OK)) {
        TRAP_EXIT(status);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_CMP_EQ_STR, op_cmp_eq_str)
    uint32_t insn = *pc;
    unsigned a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b + 1u >= regs_left || c + 1u >= regs_left);
    base[a] = lunaria_rt_str_eq(ctx, &base[b], &base[c]);
    DISPATCH_NEXT();
OP_END()

BINOP_ABC(OP_CMP_EQ_F64, op_cmp_eq_f64, bits_to_f64(base[b]) == bits_to_f64(base[c]))
BINOP_ABC(OP_CMP_LT_F64, op_cmp_lt_f64, bits_to_f64(base[b]) < bits_to_f64(base[c]))
BINOP_ABC(OP_CMP_LE_F64, op_cmp_le_f64, bits_to_f64(base[b]) <= bits_to_f64(base[c]))

OP_BEGIN(OP_MAP_FIND, op_map_find)
    if (LUNARIA_UNLIKELY(pc + 1 >= CODE_END_PTR)) {
        TRAP_OOB();
    }
    uint32_t insn = *pc;
    unsigned a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    unsigned str_key = LUNARIA_INSN_A(pc[1]) != 0;
    REG_CHECK(a >= regs_left || b >= regs_left || c + str_key >= regs_left);
    /* O(1) open-addressing fast path when base[b] is an ArcMap */
    if (base[b] != 0u && ((const ArcHeader *)(uintptr_t)base[b])->kind == ARC_KIND_MAP) {
        const ArcMap *m = (const ArcMap *)(uintptr_t)base[b];
        uint64_t result = UINT64_MAX;
        if (!str_key) {
            if (LUNARIA_UNLIKELY(m->key_kind != MAP_KEY_U64)) {
                TRAP_OOB();
            }
            result = map_find_u64_slot(m, base[c]);
        } else {
            if (LUNARIA_UNLIKELY(m->key_kind != MAP_KEY_STR || m->entry_stride < 2u)) {
                TRAP_OOB();
            }
            if (m->ctrl != NULL && m->len > 0u) {
                uint64_t cap = (uint64_t)m->cap_mask + 1u;
                for (uint64_t i = 0u; i < cap; i++) {
                    CHARGE_FUEL(1u);
                    if ((m->ctrl[i] & MAP_CTRL_OCCUPIED_BIT) != 0u &&
                        lunaria_rt_str_eq(ctx, m->entries + (size_t)i * m->entry_stride, &base[c])) {
                        result = i;
                        break;
                    }
                }
            }
        }
        base[a] = result;
        DISPATCH_TO(pc + 2);
    }
    ArrayBuffer buffer;
    uint32_t start, len;
    if (LUNARIA_UNLIKELY(!array_view(ctx, &base[b], 0, &buffer, &start, &len) ||
                         (len && buffer.width < 1u + str_key))) {
        TRAP_OOB();
    }
    uint64_t result = UINT64_MAX;
    for (uint32_t i = 0u; i < len; i++) {
        CHARGE_FUEL(1u);
        const uint64_t *entry = buffer.slots + (size_t)i * buffer.width;
        if (str_key ? lunaria_rt_str_eq(ctx, entry, &base[c]) : *entry == base[c]) {
            result = i;
            break;
        }
    }
    base[a] = result;
    DISPATCH_TO(pc + 2);
OP_END()

OP_BEGIN(OP_ARR_HDR, op_arr_hdr)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    if (LUNARIA_UNLIKELY(base[b] == 0u)) {
        TRAP_OOB();
    }
    const ArcArray *arr = (const ArcArray *)(uintptr_t)base[b];
    if (LUNARIA_UNLIKELY(arr->header.kind != ARC_KIND_ARRAY)) {
        TRAP_OOB();
    }
    base[a] = (uint64_t)(uintptr_t)arr->data;
    base[c] = (uint64_t)arr->len;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ELEM_ADDR, op_elem_addr)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    if (LUNARIA_UNLIKELY(base[b] == 0u)) {
        TRAP_OOB();
    }
    const ArcArray *arr = (const ArcArray *)(uintptr_t)base[b];
    uint64_t idx = base[c];
    if (LUNARIA_UNLIKELY(arr->header.kind != ARC_KIND_ARRAY || idx >= arr->len)) {
        TRAP_OOB();
    }
    base[a] = (uint64_t)(uintptr_t)(arr->data + (size_t)idx * arr->elem_width);
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_BOUNDS_CHECK, op_bounds_check)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    if (LUNARIA_UNLIKELY(base[a] >= base[b])) {
        TRAP_OOB();
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ELEM_ADDR_UNCHECKED, op_elem_addr_unchecked)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    if (LUNARIA_UNLIKELY(base[b] == 0u)) {
        TRAP_OOB();
    }
    const ArcArray *arr = (const ArcArray *)(uintptr_t)base[b];
    if (LUNARIA_UNLIKELY(arr->header.kind != ARC_KIND_ARRAY)) {
        TRAP_OOB();
    }
    base[a] = (uint64_t)(uintptr_t)(arr->data + (size_t)base[c] * arr->elem_width);
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_PTR_ADD8, op_ptr_add8)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    base[a] = base[b] + base[c] * 8u;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_PTR_ADD16, op_ptr_add16)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    base[a] = base[b] + base[c] * 16u;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_PTR_ADD_SCALED, op_ptr_add_scaled)
    if (LUNARIA_UNLIKELY(pc + 1 >= CODE_END_PTR)) {
        TRAP_OOB();
    }
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    uint8_t stride = LUNARIA_INSN_A(pc[1]);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    base[a] = base[b] + base[c] * ((uint64_t)stride * 8u);
    DISPATCH_TO(pc + 2);
OP_END()

OP_BEGIN(OP_ARR_GET1_RAW, op_arr_get1_raw)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    const uint64_t *data = (const uint64_t *)(uintptr_t)base[b];
    base[a] = data[base[c]];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARR_SET1_RAW, op_arr_set1_raw)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    uint64_t *data = (uint64_t *)(uintptr_t)base[b];
    data[base[c]] = base[a];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_LOAD_OFF, op_load_off)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), off = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    if (LUNARIA_UNLIKELY(base[b] == 0u)) {
        TRAP_OOB();
    }
    const uint64_t *ptr = (const uint64_t *)(uintptr_t)base[b];
    base[a] = ptr[off];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_STORE_OFF, op_store_off)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), off = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    if (LUNARIA_UNLIKELY(base[b] == 0u)) {
        TRAP_OOB();
    }
    uint64_t *ptr = (uint64_t *)(uintptr_t)base[b];
    ptr[off] = base[a];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_COPY_SLOTS, op_copy_slots)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), n = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    uint64_t *dst = (uint64_t *)(uintptr_t)base[a];
    const uint64_t *src = (const uint64_t *)(uintptr_t)base[b];
    if (LUNARIA_LIKELY(n == 2u)) {
        uint64_t s0 = src[0], s1 = src[1];
        dst[0] = s0;
        dst[1] = s1;
    } else if (n > 0u) {
        memmove(dst, src, (size_t)n * sizeof(uint64_t));
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARR_GET1, op_arr_get1)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    if (LUNARIA_UNLIKELY(base[b] == 0u)) {
        TRAP_OOB();
    }
    const ArcArray *arr = (const ArcArray *)(uintptr_t)base[b];
    uint64_t idx = base[c];
    if (LUNARIA_UNLIKELY(arr->header.kind != ARC_KIND_ARRAY ||
                         arr->elem_width != 1u ||
                         idx >= arr->len)) {
        TRAP_OOB();
    }
    base[a] = arr->data[idx];
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_ARR_SET1, op_arr_set1)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    if (LUNARIA_UNLIKELY(base[b] == 0u)) {
        TRAP_OOB();
    }
    ArcArray *arr = (ArcArray *)(uintptr_t)base[b];
    uint64_t idx = base[c];
    if (LUNARIA_UNLIKELY(arr->header.kind != ARC_KIND_ARRAY ||
                         arr->elem_width != 1u ||
                         idx >= arr->len)) {
        TRAP_OOB();
    }
    arr->data[idx] = base[a];
    DISPATCH_NEXT();
OP_END()

JMP_UNLESS_CMP(OP_JMP_UNLESS_NE, op_jmp_unless_ne, base[a] != base[b])
JMP_UNLESS_CMP(OP_JMP_UNLESS_GT_I64, op_jmp_unless_gt_i64, (int64_t)base[a] > (int64_t)base[b])
JMP_UNLESS_CMP(OP_JMP_UNLESS_GE_I64, op_jmp_unless_ge_i64, (int64_t)base[a] >= (int64_t)base[b])

JMP_UNLESS_IMM(OP_JMP_UNLESS_LT_I64_IMM, op_jmp_unless_lt_i64_imm, (int64_t)base[a] < (int64_t)imm)
JMP_UNLESS_IMM(OP_JMP_UNLESS_EQ_IMM, op_jmp_unless_eq_imm, base[a] == (uint64_t)(int64_t)imm)

LOOP_IF_CMP(OP_LOOP_IF_GT_I64, op_loop_if_gt_i64, (int64_t)base[a] > (int64_t)base[b])

OP_BEGIN(OP_RETAIN, op_retain)
    uint8_t a = LUNARIA_INSN_A(*pc);
    REG_CHECK(a >= regs_left);
    arc_retain_raw((ArcHeader *)(uintptr_t)base[a]);
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_RELEASE, op_release)
    uint8_t a = LUNARIA_INSN_A(*pc);
    REG_CHECK(a >= regs_left);
    arc_release_raw(ctx, (ArcHeader *)(uintptr_t)base[a]);
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_MAP_NEW, op_map_new)
    CHARGE_FUEL(FUEL_COST_MAP_NEW);
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), val_slots = LUNARIA_INSN_B(insn), key_kind = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left);
    uint32_t st = lunaria_rt_map_new(ctx, key_kind, val_slots, &base[a]);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        TRAP_EXIT(st);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_MAP_INSERT, op_map_insert)
    CHARGE_FUEL(FUEL_COST_MAP_INSERT);
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    uint64_t obj = base[a];
    if (LUNARIA_UNLIKELY(obj == 0u)) {
        uint32_t st = lunaria_rt_map_new(ctx, MAP_KEY_U64, 1u, &obj);
        if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
            TRAP_EXIT(st);
        }
        base[a] = obj;
    }
    ArcMap *m = (ArcMap *)(uintptr_t)obj;
    if (LUNARIA_UNLIKELY(m->header.kind != ARC_KIND_MAP || m->key_kind != MAP_KEY_U64)) {
        TRAP_OOB();
    }
    REG_CHECK((uint32_t)c + (uint32_t)m->val_width > regs_left);
    uint64_t key = base[b];
    if (LUNARIA_LIKELY(map_try_insert_u64_fast(m, key, &base[c]))) {
        DISPATCH_NEXT();
    }
    uint32_t st = lunaria_rt_map_insert_u64(ctx, obj, key, &base[c]);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        TRAP_EXIT(st);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_MAP_GET, op_map_get)
    CHARGE_FUEL(FUEL_COST_MAP_GET);
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a + 1u >= regs_left || b >= regs_left || c >= regs_left);
    uint64_t obj = base[b];
    if (LUNARIA_UNLIKELY(obj == 0u)) {
        base[a] = 0u;
        base[a + 1u] = 0u;
        DISPATCH_NEXT();
    }
    const ArcMap *m = (const ArcMap *)(uintptr_t)obj;
    if (LUNARIA_UNLIKELY(m->header.kind != ARC_KIND_MAP ||
                         m->key_kind != MAP_KEY_U64 ||
                         m->val_width != 1u)) {
        TRAP_OOB();
    }
    uint64_t idx = map_find_u64_slot(m, base[c]);
    if (idx != UINT64_MAX) {
        base[a] = m->entries[(size_t)idx * m->entry_stride + 1u];
        base[a + 1u] = 1u;
    } else {
        base[a] = 0u;
        base[a + 1u] = 0u;
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_MAP_NEXT, op_map_next)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left || c >= regs_left);
    uint64_t obj = base[b];
    uint64_t cursor = base[c];
    if (obj == 0u) {
        base[a] = UINT64_MAX;
        DISPATCH_NEXT();
    }
    const ArcHeader *hdr = (const ArcHeader *)(uintptr_t)obj;
    if (hdr->kind == ARC_KIND_MAP) {
        const ArcMap *m = (const ArcMap *)hdr;
        uint64_t result = UINT64_MAX;
        if (m->ctrl != NULL && m->len > 0u) {
            uint64_t cap = (uint64_t)m->cap_mask + 1u;
            if (cursor < cap) {
                for (uint64_t i = cursor; i < cap; i++) {
                    CHARGE_FUEL(1u);
                    if ((m->ctrl[i] & MAP_CTRL_OCCUPIED_BIT) != 0u) {
                        result = i;
                        break;
                    }
                }
            }
        }
        base[a] = result;
        DISPATCH_NEXT();
    }
    if (hdr->kind == ARC_KIND_ARRAY) {
        const ArcArray *arr = (const ArcArray *)hdr;
        base[a] = (cursor < (uint64_t)arr->len) ? cursor : UINT64_MAX;
        DISPATCH_NEXT();
    }
    TRAP_OOB();
OP_END()

OP_BEGIN(OP_CAST, op_cast)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), kind = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b >= regs_left);
    uint64_t out = 0u;
    if (LUNARIA_UNLIKELY(!eval_cast(base[b], kind, &out))) {
        TRAP_OOB();
    }
    base[a] = out;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_STR_RETAIN, op_str_retain)
    uint8_t a = LUNARIA_INSN_A(*pc);
    REG_CHECK(a + 1u >= regs_left);
    if ((uint8_t)(base[a + 1u] >> STR_TAG_SHIFT) == STR_TAG_HEAP) {
        arc_retain_raw((ArcHeader *)(uintptr_t)base[a]);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_STR_RELEASE, op_str_release)
    uint8_t a = LUNARIA_INSN_A(*pc);
    REG_CHECK(a + 1u >= regs_left);
    if ((uint8_t)(base[a + 1u] >> STR_TAG_SHIFT) == STR_TAG_HEAP) {
        arc_release_raw(ctx, (ArcHeader *)(uintptr_t)base[a]);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_STR_LEN, op_str_len)
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);
    REG_CHECK(a >= regs_left || b + 1u >= regs_left);
    uint64_t hi = base[b + 1u];
    uint8_t tag = (uint8_t)(hi >> STR_TAG_SHIFT);
    base[a] = (tag == STR_TAG_HEAP) ? (uint64_t)(uint32_t)hi : (uint64_t)tag;
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_STR_CONCAT, op_str_concat)
    CHARGE_FUEL(FUEL_COST_STR_CONCAT);
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a + 1u >= regs_left || b + 1u >= regs_left || c + 1u >= regs_left);
    uint32_t st = lunaria_rt_str_concat(ctx, &base[b], &base[c], &base[a]);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        TRAP_EXIT(st);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_STR_SLICE, op_str_slice)
    CHARGE_FUEL(FUEL_COST_STR_SLICE);
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), c = LUNARIA_INSN_C(insn);
    REG_CHECK(a + 1u >= regs_left || b + 1u >= regs_left || c + 1u >= regs_left);
    uint32_t st = lunaria_rt_str_slice(ctx, &base[b], base[c], base[c + 1u], &base[a]);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        TRAP_EXIT(st);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_FMT_NEW, op_fmt_new)
    uint8_t a = LUNARIA_INSN_A(*pc);
    REG_CHECK(a >= regs_left);
    uint32_t st = lunaria_rt_fmt_new(ctx, &base[a]);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        TRAP_EXIT(st);
    }
    DISPATCH_NEXT();
OP_END()

OP_BEGIN(OP_FMT_PUSH, op_fmt_push)
    if (LUNARIA_UNLIKELY(pc + 1 >= CODE_END_PTR)) {
        TRAP_OOB();
    }
    uint32_t insn = *pc;
    uint32_t spec = pc[1];
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn), kind = LUNARIA_INSN_C(insn);
    REG_CHECK(a >= regs_left || b + (kind == FMT_KIND_STR ? 1u : 0u) >= regs_left);
    uint32_t st = lunaria_rt_fmt_push(ctx, base[a], &base[b], kind, spec);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        TRAP_EXIT(st);
    }
    DISPATCH_TO(pc + 2);
OP_END()

OP_BEGIN(OP_FMT_FINISH, op_fmt_finish)
    CHARGE_FUEL(FUEL_COST_FMT_FINISH);
    uint32_t insn = *pc;
    uint8_t a = LUNARIA_INSN_A(insn), b = LUNARIA_INSN_B(insn);
    REG_CHECK(a + 1u >= regs_left || b >= regs_left);
    uint32_t st = lunaria_rt_fmt_finish(ctx, base[b], &base[a]);
    if (LUNARIA_UNLIKELY(st != STATUS_OK)) {
        TRAP_EXIT(st);
    }
    DISPATCH_NEXT();
OP_END()

#undef REG_CHECK
#undef CODE_END_PTR
#undef UNUSED_FAST_VARS
#undef ARRAY_ACCESS
#undef BINOP_ABC
#undef JMP_COND
#undef JMP_UNLESS_CMP
#undef JMP_UNLESS_IMM
#undef CHARGE_FUEL
#undef LOOP_IF_CMP
#undef DECODE_DROP_MASKS
