# C11 (`-O3`) vs Lunaria Annua (`--release`) Benchmark Report

## 1. Environment

| Property | Value |
|---|---|
| **CPU** | Apple M2 Pro (12 cores) |
| **RAM** | 32 GiB (`34,359,738,368` bytes) |
| **OS** | macOS 27.2 (Build `26B123`, `arm64-apple-darwin27.2.0`) |
| **C Compiler** | Apple clang version `21.0.0` (`clang-2100.3.34.2`), `-std=c11 -O3` |
| **Rust Compiler** | `rustc 1.100.0 (0ef1bc386 2026-11-09)` |
| **VM Dispatch Mode** | `LUNARIA_USE_MUSTTAIL=1` (`__has_attribute(musttail)` active on Apple clang 21) |
| **Runner** | [`benches/c_vs_luna/run.sh`](run.sh) (`cargo build --release -p lunaria-cli --offline`) |

## 2. Methodology

- **Separate compile time vs execution time**:
  - C benchmarks are compiled ahead-of-time with `cc -std=c11 -O3 -Wall -Wextra`.
  - `.luna` benchmarks are compiled ahead-of-time with `lunac build <src>.luna -o <out>.lbc --json`, and then executed from `.lbc` bytecode via `lunac run <out>.lbc --fuel 1000000000 --json`.
- **Anti-constant-folding & result parity**:
  - C inputs (`limit`, `n`, `count`) are passed through `volatile` locals so `clang -O3` cannot constant-fold entire loops at compile time, while keeping the loop bodies in registers.
  - Every matching C and `.luna` benchmark produces the exact same `i64` output, verified by `run.sh`.
- **Warmup & timing**:
  - C benchmarks run internal `clock_gettime(CLOCK_MONOTONIC, ...)` loops (`5–10` warmup runs, `15–31` timed runs) to avoid `dyld` process-startup noise on sub-millisecond kernels.
  - Lunaria VM benchmarks run `3` warmup invocations + `11` timed invocations of `lunac run <.lbc>` via `time.perf_counter_ns()`.
  - To separate `lunac` process startup + `.lbc` decode + `Vm::new` overhead from VM execution time, we measure a `00_noop.lbc` baseline (**3.825 ms** median, **3.691 ms** min) and report both **Luna Raw** and **Luna Net** (`max(1, raw_median - noop_median)`).

## 3. Compile-Time Comparison

| Benchmark | C11 `-O3` (ms) | `lunac build` (ms) | `.lbc` Size (bytes) | VM Instructions |
|---|---:|---:|---:|---:|
| `00_noop` | 103.74 | 280.20 *(cold)* | 60 | 6 |
| `01_int_loop` | 77.84 | 5.00 | 252 | 48 |
| `02_fib` | 77.40 | 4.35 | 144 | 25 |
| `03_struct_loop` | 82.14 | 4.38 | 356 | 72 |
| `04_arena_alloc` | 90.83 | 5.05 | 220 | 42 |

Warm `lunac build` compiles `.luna` to `.lbc` in **4.3–5.0 ms** (~15–18× faster than `cc -O3`).

## 4. Execution Results (Median)

| Benchmark | Workload / Ops | C `-O3` Median (ms) | C `-O3` Min (ms) | Luna Raw Median (ms) | Luna Net Median (ms) | Luna Min (ms) | Ratio (Net / C) | Luna Net ns/op | Luna Net Ops/sec |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `01_int_loop` | 1,000,000 Collatz-like loop iters | 2.307 | 2.207 | 39.338 | 35.512 | 38.341 | **15.4×** | 35.5 ns | 28,159,430 |
| `02_fib` | `fib(28)` = `317811` (1,028,457 calls) | 0.893 | 0.834 | 17.573 | 13.748 | 17.157 | **15.4×** | 13.4 ns | 74,810,028 |
| `03_struct_loop` | 200,000 `Vec2` `dot` + `step` iters | 0.359 | 0.357 | 18.520 | 14.694 | 18.174 | **40.9×** | 73.5 ns | 13,610,573 |
| `04_arena_struct_200k` | 200,000 `DrawItem` (32B) vs C `malloc/free` | 2.087 | 2.051 | 11.447 | 7.622 | 10.816 | **3.7×** | 38.1 ns | 26,241,412 |
| `04b_vm_arena_2k` | 2,000 × 32B `OP_ARENA_ALLOC` vs C bump | 0.001 | 0.001 | 3.723 | *< noise floor* | 3.412 | *N/A (see below)* | — | — |

### Honest Notes on Arena Benchmarks (`04_arena_alloc` & `04b_vm_arena_alloc`)

1. **`04_arena_alloc.luna` (`arena struct DrawItem`)**: Inspection of `crates/lunaria-compiler/src/codegen.rs` shows that `lunaria-compiler` currently lowers `arena struct` literals inline into register slots rather than emitting `OP_ARENA_ALLOC`. Thus `04_arena_alloc.luna` measures inline register-allocated struct construction/field access in a loop (**7.622 ms** net), compared against C `malloc(32)` + `free()` (**2.087 ms**).
2. **`04b_vm_arena_alloc.lbc` (direct `OP_ARENA_ALLOC`)**: To still exercise the real `op_arena_alloc -> lunaria_rt_arena_alloc -> FrameArena::alloc_layout` path, [`gen_arena_lbc.py`](gen_arena_lbc.py) emits a `.lbc` module that executes `OP_ARENA_ALLOC` (`32` bytes, `align_shift = 3`) `2,000` times (`64,000` bytes inside the default `64 KiB` `FrameArena`). Its raw CLI time (**3.723 ms**) is indistinguishable from `00_noop` (**3.825 ms**), confirming that 2,000 `OP_ARENA_ALLOC` calls complete well below the ~3.8 ms `lunac` process-startup resolution, though sub-millisecond timing requires an in-process Rust harness.

## 5. Bottleneck Analysis

Inspecting `crates/lunaria-vm/csrc/vm_dispatch.c` and `crates/lunaria-compiler/src/codegen.rs` explains the observed ratios:

1. **Per-instruction register & PC bounds checking (`vm_dispatch.c`)**:
   - Every register-reading instruction (`op_add_i64`, `op_mov`, `op_cmp_lt_i64`, etc.) calls `reg_in_bounds(ctx, base, r)` up to 3 times per instruction, computing `(uint32_t)(base - ctx->regs_base)` and comparing against `ctx->regs_cap`.
   - `DISPATCH_TO(next_pc)` also checks `_npc < ctx->code_base || (uint64_t)(_npc - ctx->code_base) >= ctx->code_len` on every single instruction dispatch.
   - In `01_int_loop`, this adds ~10–20 extra bounds-check operations per loop iteration on top of the `musttail` indirect call.
2. **Lack of function/method inlining in `lunaria-compiler` (`codegen.rs`)**:
   - `01_int_loop` and `02_fib` are both **15.4×** slower than C `-O3`, whereas `03_struct_loop` jumps to **40.9×** slower.
   - In C `-O3`, `vec2_dot` and `vec2_step` are inlined into registers; in Lunaria, each of the 200,000 iterations executes 3 full `OP_CALL` / `OP_RET` round-trips (600,000 calls total), each paying fuel decrement, `func_table` lookup, `CallFrame` push/pop, `base` re-anchoring, and register `OP_MOV`s for struct fields.
3. **C-to-Rust FFI boundary on `OP_ARENA_ALLOC` and `OP_ARC_*`**:
   - `op_arena_alloc` calls `lunaria_rt_arena_alloc(ctx, ...)` across the C-to-Rust FFI boundary on every allocation rather than bumping a pointer cached directly in `VmContext`.
4. **Fuel check on every `OP_JMP_BACK` and `OP_CALL`**:
   - `op_jmp_back` and `op_call` decrement `fuel -= 1` and branch on `fuel <= 0`. While far cheaper than per-instruction bounds checks, it still adds a conditional branch to every loop back-edge and call.

## 6. Top 3 Actionable Optimization Recommendations

1. **Validate register & PC bounds at `.lbc` load/decode time (or `OP_CALL` entry)**:
   - Since `max_stack_size` is already declared in `FunctionMeta` and checked in `op_call`, verifying register indices (`reg < max_stack_size`) and jump targets (`0 <= target < code_len`) once during `Module::decode` eliminates all per-instruction `reg_in_bounds` and `DISPATCH_TO` PC-bounds checks from `vm_dispatch.c`.
2. **Add a small-function / method inlining pass in `lunaria-compiler`**:
   - Inlining leaf functions and value-struct methods (such as `Vec2.dot` and `Vec2.step`) before register allocation eliminates `OP_CALL`/`OP_RET` frame re-anchoring and struct-field `OP_MOV` copies, directly addressing the 40.9× gap in `03_struct_loop`.
3. **Inline `FrameArena` bump pointer in `VmContext`**:
   - Expose `arena_ptr` and `arena_base` in `VmContext` (`vm_context.h`) so `op_arena_alloc` performs a 3-instruction downward pointer bump in C and only calls into Rust (`lunaria_rt_arena_alloc`) on the slow/OOM path, and wire `arena struct` in `codegen.rs` to emit `OP_ARENA_ALLOC` when heap/arena indirection is required.
