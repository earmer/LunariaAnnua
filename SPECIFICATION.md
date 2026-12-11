# Lunaria System & Bytecode Standard — VM, `.lbc` v3, Compiler Pipeline & Host ABI

**Status:** Normative Living Standard (LBC v3 Baseline)
**Normative Core Language Reference:** [`CORE_SEMANTICS.md`](./CORE_SEMANTICS.md)
**Informative v2 Proposals:** [`SYNTAX_V2_CONCEPT.md`](./SYNTAX_V2_CONCEPT.md) | [`ARCHITECTURE_BOUNDARIES.md`](./ARCHITECTURE_BOUNDARIES.md)

---

## 0. Conformance, Scope & Notation `[conformance]`

1. The key words **MUST**, **MUST NOT**, **REQUIRED**, **SHALL**, **SHALL NOT**, **SHOULD**, **MAY**, and **OPTIONAL** in this document are to be interpreted as described in RFC 2119.
2. **Division of Authority:**
   - [`CORE_SEMANTICS.md`](./CORE_SEMANTICS.md) is the normative authority for source-level static rejection and observable execution outcomes of the host-free `[CORE]` subset.
   - This document (`SPECIFICATION.md`) is the normative authority for architectural tier boundaries (`[arch]`), the `.lbc` v3 binary format (`[lbc]`), the 32-bit virtual machine ISA, calling convention, and execution loop (`[isa]`), runtime memory layouts and reclamation algorithms (`[mem]`), compiler SSA verification invariants (`[ir]`), and native Rust/C/Go host ABIs (`[ffi]`).
   - Sections marked *Informative* (including `[annex.v2]` and `[annex.bench]`) provide design rationale, benchmark baselines, and scheduled v2 evolution targets; agents implementing or debugging LBC v3 MUST NOT treat `[annex.v2]` proposals as active LBC v3 grammar or opcodes.
3. **Agentic Traceability:** Every normative requirement, layout table, and algorithm carries a bracketed anchor (e.g., `[lbc.decode.algo]`, `[isa.abi]`, `[isa.call_host]`). Implementations and tests SHOULD reference these anchors directly.
4. **Numeric & Byte Conventions:** Unless explicitly stated otherwise, multi-byte integers in binary streams use **little-endian** two's-complement encoding (`u16 LE`, `u32 LE`, `u64 LE`). Bit `0` denotes the least-significant bit (LSB).

---

## 1. System Architecture & Tier Boundaries `[arch]`

### 1.1 Workspace Implementation Mapping `[arch.crates]`

| Crate | Normative Clauses Implemented | Primary Artefacts |
| :--- | :--- | :--- |
| `lunaria-handles` | `[mem.handles]`, `[mem.arena]` | `HandleKey`, `SlotMap<T>`, `FrameArena`, `Checkpoint` |
| `lunaria-vm` | `[lbc]`, `[isa]`, `[mem.arc]`, `[ffi.host_reg]` | `Module`, `Opcode`, `Vm`, `VmContext`, `csrc/vm_dispatch.c`, `csrc/vm_ops.inc`, `ArcHeap`, `HostRegistry` |
| `lunaria-syntax` | `CORE_SEMANTICS.md` `[grammar]` | `Lexer`, `Parser`, `AstArena`, `Interner` (`lasso`), `Diagnostic` |
| `lunaria-compiler` | `CORE_SEMANTICS.md` `[static.reject]`, `[ir]` | `ModuleResolver`, `TypeChecker`, `SemFunc`, `pass_sem_arc`, `IrFunc`, `verify_ir_with_sigs`, `verify_flat_ir`, `allocate_regs`, `emit` |
| `lunaria-ffi` | `[ffi.pod]`, `[ffi.uniform]`, `[ffi.c_abi]` | `StructLayoutSchema`, `UniformPacking`, `LunariaUiStyle`, `extern "C"` arena/layout exports |
| `lunaria-stdlib` | `[ffi.stdlib]` | `std.math`, `std.io`, `std.fs` (`VfsBackend`), `HotReloadRuntime` |
| `lunaria-cli` | `[cli]` | `lunac build`, `lunac run` (`--strip`, `--fuel`, `--entry`, `--json`) |

### 1.2 Normative Three-Tier Boundary `[arch.tiers]`

1. **Tier 0 (Core Language & VM — `lunaria-handles`, `lunaria-vm`, `lunaria-syntax`, `lunaria-compiler`, plus layout-schema primitives in `lunaria-ffi`):**
   - MUST remain self-contained and free of platform windowing, GPU, or widget dependencies. *(Note: `lunaria-ffi` currently straddles Tier 0 (`StructLayoutSchema`, `UniformPacking`, `c_abi` arena exports) and Tier 1 (`ui.rs` `taffy` bridge, scheduled for extraction into a standalone host crate per `[annex.v2]`).)*
   - MUST require only a standard Rust Stable compiler (Edition 2024, MSRV 1.85) and a C99 compiler.
   - MUST NOT allocate executable pages (`PROT_EXEC`) at runtime.
2. **Tier 1 (Headless Host Bridges — `lunaria-stdlib`, `lunaria-ffi::ui`, and embedder crates):**
   - Exposes host capabilities exclusively through `@host fn` registrations (`HostRegistry`) and shared `#[repr(C)]` memory buffers (`FrameArena`, `StructLayoutSchema`).
   - MUST NOT embed opinionated UI widget hierarchies or visual themes inside Tier 0.
3. **Tier 2 (Pure `.luna` Libraries & Applications):**
   - Higher-level component frameworks, DSLs, and application state machines MUST layer atop Tier 0/1 in `.luna` source code without requiring custom VM opcodes.

---

## 2. `.lbc` Version 3 Binary Format Standard `[lbc]`

### 2.1 Binary Stream Layout `[lbc.binary]`

A valid `.lbc` v3 module byte stream MUST conform to the following sequential layout (minimum valid length: `24` bytes for 0 functions, 0 constants, 0 instructions, no optional sections, and 4-byte CRC32):

| Offset | Field | Type / Encoding | Constraints & Description |
| :--- | :--- | :--- | :--- |
| `0..4` | `magic` | `u32 BE` | MUST equal `0x4C554E41` (ASCII `"LUNA"`). |
| `4..6` | `version` | `u16 LE` | MUST equal `3` (`LBC_VERSION`). |
| `6..8` | `flags` | `u16 LE` | Bitmask of `HAS_HOST_IMPORTS = 0x0001`, `HAS_DEBUG_INFO = 0x0002`. Bits `2..=15` MUST be `0`. |
| `8..12` | `func_count` | `u32 LE` | Number of 8-byte `FunctionMeta` records ($N_f$). |
| `12..16` | `const_count` | `u32 LE` | Number of 8-byte `u64` constant-pool entries ($N_c$). |
| `16..20` | `code_count` | `u32 LE` | Number of 4-byte `Instruction` words ($N_i$). |
| `20 .. +8*N_f` | `functions` | `FunctionMeta[N_f]` | Each record: `entry_pc: u32 LE`, `num_params: u8`, `max_stack_size: u8`, `pad: [u8; 2]` (`[0, 0]` on encode). |
| `+8*N_c` | `constants` | `u64 LE [N_c]` | 64-bit integer words, IEEE 754 `f64` bit-patterns, `DropDesc` bitmask words, and word-packed string constants (`[lbc.str_const]`). |
| `+4*N_i` | `code` | `u32 LE [N_i]` | Instruction stream indexed by word PC `0 .. N_i`. |
| *(optional)* | `host_imports` | `HostImportsSection` | Present iff `(flags & 0x0001) != 0` (`[lbc.host_imports]`). |
| *(optional)* | `debug_info` | `DebugInfoSection` | Present iff `(flags & 0x0002) != 0` (`[lbc.debug]`); omitted (`0` bytes) when built with `--strip`. |
| `len-4 .. len` | `crc32` | `u32 LE` | IEEE 802.3 CRC32 (initial `0xFFFFFFFF`, reflected polynomial `0xEDB88320`, final XOR `0xFFFFFFFF`) computed over bytes `0 .. len-4`. |

### 2.2 Constant-Pool String Packing & Optional Sections `[lbc.sections]`

1. **Word-Packed String Constants (`[lbc.str_const]`):**
   - String literals referenced by `OP_LOAD_STR(A, D)` are stored directly inside the `constants` (`u64 LE [N_c]`) array starting at index `D` (not in `host_imports`):
     - `constants[D]`: `byte_len as u64` ($L$).
     - `constants[D + 1 .. D + 1 + ceil(L / 8)]`: UTF-8 payload bytes packed in 8-byte little-endian `u64` chunks, with any trailing unused bytes in the final `u64` word padded with `0x00`.
   - `DecodeModule` decodes `constants` as raw `u64` words without interpreting string boundaries. Bounds checking (`D + 1 + ceil(L / 8) <= consts_len`), UTF-8 validation (`STATUS_TRAP_OOB` on invalid UTF-8), and `ARC_KIND_STRING` `ArcBytes` allocation (`[0, 0]` when `L == 0`; `STATUS_TRAP_OOM` on heap cap overflow) MUST occur dynamically when `OP_LOAD_STR` executes.
2. **`HostImportsSection` (`[lbc.host_imports]`):**
   - Encoded as `StringVecU32`: `count: u32 LE` ($N_h$), followed by $N_h$ entries each consisting of `byte_len: u32 LE` followed by `byte_len` valid UTF-8 bytes naming an imported `@host fn` symbol indexed by `D` in `OP_CALL_HOST(A, D)`.
3. **`DebugInfoSection` (`[lbc.debug]`):**
   - `files`: `StringVecU32` (`count: u32 LE`, followed by `count` entries of `byte_len: u32 LE` + UTF-8 bytes).
   - `func_names`: `StringVecU32` (`count: u32 LE`, followed by `count` entries of `byte_len: u32 LE` + UTF-8 bytes).
   - `line_count: uleb32` ($N_L$, unsigned 32-bit LEB128 of at most 5 bytes where the 5th byte MUST NOT overflow `u32`), followed by $N_L$ delta-compressed `LineEntry` triples initialized with `prev_pc: u32 = 0` and `prev_line: i64 = 0`:
     1. `pc_delta: uleb32` $\rightarrow$ `pc = prev_pc.checked_add(pc_delta)` (MUST fail with `DecodeError::UnexpectedEof` on `u32` overflow).
     2. `file_id: uleb32` $\rightarrow$ file table index (validated in `[lbc.decode.algo]` step 13).
     3. `line_zigzag: uleb32` $\rightarrow$ `line_delta = (((line_zigzag >> 1) as i32) ^ -((line_zigzag & 1) as i32)) as i64`; `next_line = prev_line + line_delta`. If `next_line < 0` or `next_line > u32::MAX as i64`, decoding MUST fail with `DecodeError::UnexpectedEof`.
     4. Set `prev_pc = pc`, `prev_line = next_line`.

### 2.3 Algorithm: `DecodeModule(bytes)` `[lbc.decode.algo]`

A conforming decoder (`Module::decode`) MUST execute the following validation steps in exact precedence order:

1. If `bytes.len() < 24`, fail with `DecodeError::UnexpectedEof`.
2. Split `bytes` at `bytes.len() - 4` into `(payload, crc_bytes)`. Let `expected_crc = u32::from_le_bytes(crc_bytes)` and `actual_crc = crc32(payload)`.
3. If `expected_crc != actual_crc`:
   1. Let `magic = u32::from_be_bytes(payload[0..4])`. If `magic != 0x4C554E41`, fail with `DecodeError::InvalidMagic(magic)`.
   2. Let `ver = u16::from_le_bytes(payload[4..6])`. If `ver != 3`, fail with `DecodeError::UnsupportedVersion(ver)`.
   3. Fail with `DecodeError::ChecksumMismatch { expected: expected_crc, actual: actual_crc }`.
4. Read `magic` (`u32 BE`); if `!= 0x4C554E41`, fail with `InvalidMagic`.
5. Read `version` (`u16 LE`); if `!= 3`, fail with `UnsupportedVersion`.
6. Read `flags` (`u16 LE`); if `(flags & !0x0003) != 0`, fail with `UnexpectedEof`.
7. Read `func_count`, `const_count`, `code_count` (`u32 LE`). Verify via checked arithmetic that `8 * func_count + 8 * const_count + 4 * code_count` does not exceed remaining `payload` bytes; otherwise fail with `UnexpectedEof`.
8. Decode `functions`, `constants`, and `code`.
9. If `(flags & 0x0001) != 0`, decode `HostImportsSection` (failing with `UnexpectedEof` on truncated bounds or invalid UTF-8).
10. If `(flags & 0x0002) != 0`, decode `DebugInfoSection` (`[lbc.debug]`, failing with `UnexpectedEof` on truncated bounds, invalid UTF-8, `uleb32` overflow, `pc` overflow, or `next_line` outside `0..=u32::MAX`).
11. If unread bytes remain in `payload`, fail with `DecodeError::TrailingBytes`.
12. For each function index `fn_index` in `0 .. functions.len()`:
    1. If `(functions[fn_index].entry_pc as usize) >= code.len()`, fail with `DecodeError::InvalidFunctionEntryPc { fn_index, entry_pc, code_len: code.len() }` (note: when `code.len() == 0`, any non-empty `functions` table unconditionally fails this check).
13. If `debug_info` is present, for each `line_index` in `0 .. line_table.len()`:
    1. If `(line_table[line_index].file_id as usize) >= files.len()`, fail with `DecodeError::InvalidDebugFileId { line_index, file_id, files_len: files.len() }`.
14. Return decoded `Module`.

---

## 3. Virtual Machine Architecture, Calling Convention & 32-Bit ISA `[isa]`

### 3.1 Execution State, Defaults & Trap Cleanup `[isa.state]`

1. **Status Codes (`VmStatus` / `uint32_t`):**
   - `STATUS_OK = 0`
   - `STATUS_TRAP_FUEL = 2`
   - `STATUS_TRAP_OOB = 3`
   - `STATUS_TRAP_OOM = 4`
2. **Architectural Limits & Defaults (`VmConfig`):**
   - Virtual register window per frame: 8-bit index `0..=255` (`u64` per register slot).
   - `DEFAULT_REGS_CAP = 4096` slots (`32 KiB`).
   - `MAX_CALL_DEPTH = 256` (`CallFrame` size = `16` bytes: `func_id: u32`, `base_offset: u32`, `saved_pc: u32`, `ret_reg: u8`, `_pad: [u8; 3]`).
   - `DEFAULT_CTX_CAP = 256` slots (auxiliary `u64` stack `ctx_stack`).
   - `DEFAULT_FUEL = 1_000_000` in embedded `VmConfig::default()`; overridden to `u64::MAX` in `lunac run` unless `--fuel <n>` is passed.
   - `max_heap_bytes = 64 MiB` (`67_108_864` bytes) in `VmConfig::default()` (`usize::MAX` in standalone `ArcHeap::new()`).
3. **Entry Validation:** Prior to entering `lunaria_vm_run`, if `ctx == NULL`, `code_base == NULL`, `regs_base == NULL`, `pc_idx >= code_len`, or `base_offset >= regs_cap`, the kernel MUST set `ctx->status = STATUS_TRAP_OOB` and return `STATUS_TRAP_OOB`.
4. **Trap Recovery & Stack-Trace Preservation (`Vm::exec_kernel`):** When `lunaria_vm_run` exits with `status != STATUS_OK`, the safe Rust `Vm` wrapper (`clear_trap_state`) MUST release all live allocations in `ArcHeap` (`live_count == 0`, `allocated_bytes == 0`), zero `regs` and `ctx_stack`, and reset `ctx_len = 0`, while **preserving** `pc_idx`, `base_offset`, `frame_count`, and `frames` so cold-path `Vm::stack_trace()` can reconstruct the faulting call stack.

### 3.2 Calling & Multi-Slot Return Convention `[isa.abi]`

1. **Parameter Passing:** Flattened word slots of all function parameters occupy contiguous registers `r0 .. r_{S - 1}` at the base of the callee's sliding window (`FunctionMeta.num_params = S`).
2. **Module Entry Thunk:** When an entry `main` function exists at `main_idx > 0`, `functions[0]` at `pc = 0` is a 2-instruction synthetic thunk (`max_stack_size = 1`): `OP_CALL(win_off = 1, func_id = main_idx, ret_reg = 0)` followed by `OP_HALT` (placing `main`'s first return slot into global register `r0`).
3. **Multi-Slot VM Function Returns (`OP_CALL` / `OP_RET` / `OP_CTX_PUSH` / `OP_CTX_POP`):**
   - Because `OP_RET(A)` transfers exactly 1 register slot (`base[A]` $\rightarrow$ caller `base[ret_reg]`), functions returning $K > 1$ flattened slots (`LunaStr`, multi-slot value `struct`, or `?T`) MUST pass slots `1 .. K-1` via `ctx_stack`:
     - **Callee Epilogue:** Push extra return slots in **reverse order** (`for i in (1..K).rev() { OP_CTX_PUSH(slot_reg[i]) }`), then execute `OP_RET(slot_reg[0])`.
     - **Caller Continuation:** Immediately following `OP_CALL(win_off, func_id, ret_reg_0)`, execute `OP_CTX_POP(ret_reg[i])` in **forward order** for `i in 1..K`.
   - Functions returning `unit` (`0` logical slots) return `0u64` in a scratch slot via `OP_RET`.
4. **Host Function Window Convention (`OP_CALL_HOST(A, D)`):**
   - `HostCall` operates on `window = &mut regs[base_offset + A ..]`.
   - Parameters are read at their cumulative flattened slot offsets (`slot_offset = sum of slot widths of preceding parameters`; e.g., for `(a: str, b: str)`, `a` occupies `window[0..=1]` and `b` occupies `window[2..=3]`).
   - 1-slot scalar returns write `window[0]`; 2-slot `str` returns (`HostCall::ret_str`) write `(ptr, byte_len)` directly to `window[0..=1]` (never `ctx_stack`).

### 3.3 Instruction Word Formats & Multi-Word Protocols `[isa.encoding]`

```text
ABC : [ C: u8 (31..24) | B: u8 (23..16) | A: u8 (15..8) | Op: u8 (7..0) ]
AD  : [        D / SD: u16 / i16 (31..16) | A: u8 (15..8) | Op: u8 (7..0) ]
E   : [                E: i24 (31..8)                     | Op: u8 (7..0) ]
```

- **Fuel-First Ordering Rule:** Every opcode with non-zero fuel cost (`OP_JMP_BACK`, `OP_CALL`, `OP_CALL_HOST`, `OP_ARC_ALLOC`, `OP_STR_CONCAT`, `OP_STR_SLICE`, and per-step `OP_MAP_FIND`) MUST deduct fuel **before** validating register/table/heap bounds; if `fuel < cost`, `fuel` becomes `0` and execution exits immediately with `STATUS_TRAP_FUEL`.
- **Register Bounds Rule:** Every register operand `r` (or span `r .. r + width`) accessed in active window `base` MUST satisfy `r + width <= regs_left` (`regs_cap - base_offset`), else `STATUS_TRAP_OOB`. *(Exception: `OP_CALL` does not validate `C = ret_reg` at call time; `OP_RET` validates `caller_frame.base_offset + caller_frame.ret_reg < regs_cap` upon return.)*
- **Auxiliary Word Protocol A — `DECODE_DROP_MASKS(has_aux)` (`OP_ARC_ALLOC`, `OP_ARRAY_NEW`):**
  - `DROP_MASK_NONE = 0xFFFF` (reserving `0xFFFF` as sentinel; mask constant-pool indices MUST be $\le 65534$).
  - If `has_aux == 0`: `arc_mask = 0`, `str_mask = 0`, `next_pc = pc + 1`.
  - If `has_aux != 0`: verify `pc + 1 < code_end` (`TRAP_OOB`), read `aux = pc[1]`, `aci = aux & 0xFFFF`, `sci = aux >> 16`. Resolve each non-`0xFFFF` index against `consts_base` (`TRAP_OOB` if `>= consts_len`), and set `next_pc = pc + 2`.
- **Auxiliary Word Protocol B — `ARRAY_ACCESS` (`OP_ARRAY_LOAD`, `OP_ARRAY_STORE`):**
  - Always **2 words** (`next_pc = pc + 2`). `pc[0]` (`ABC`): `A` = transfer register base, `B` = collection register, `C` = index register. `pc[1]` (`ABC`): `A` = `width` (`TRAP_OOB` if `0`), `B` = `offset`, `C` = `is_slice`.
  - If `is_slice == 0`, `base[B]` holds an `ArcArray*` (or `0` representing an empty `len = 0` array; `TRAP_OOB` if non-null with `kind != ARC_KIND_ARRAY`).
  - If `is_slice != 0`, `base[B..B+1]` holds a 2-slot slice view: `base[B]` = `ArcArray*` (or `0`) and `base[B+1]` = `((start as u64) << 32) | (len as u64)`, requiring `start <= arr.len && len <= arr.len - start` (`TRAP_OOB`).
  - Traps with `STATUS_TRAP_OOB` if `(uint64_t)base[C] >= len` or `offset + width > arr.elem_width`.
- **Auxiliary Word Protocol C — `OP_MAP_FIND`:**
  - Always **2 words** (`next_pc = pc + 2`). `pc[0]` (`ABC`): `A` = result register, `B` = backing `ArcArray*` register (`0` permitted as empty map), `C` = key register (`1` slot, or `2` slots if `str_key`). `pc[1]`: `str_key = (LUNARIA_INSN_A(pc[1]) != 0)`.
  - Traps `STATUS_TRAP_OOB` if `base[B] != 0` has `kind != ARC_KIND_ARRAY` or `len > 0 && elem_width < 1 + str_key`. Charges `1` fuel per entry inspected; writes matching `0 .. len-1` index or `UINT64_MAX` on miss to `base[A]`.

### 3.4 Normative LBC v3 Opcode Table `[isa.opcodes]`

| Hex | Opcode | Fmt | Words | Fuel | Operational Semantics (`base` = current frame window) |
| :---: | :--- | :---: | :---: | :---: | :--- |
| `0x00` | `OP_NOP` | — | 1 | 0 | No operation; `pc += 1`. |
| `0x01` | `OP_HALT` | — | 1 | 0 | Commit state (`pc + 1`) and exit VM with `STATUS_OK`. |
| `0x02` | `OP_MOV` | `ABC` | 1 | 0 | `base[A] = base[B]`. |
| `0x03` | `OP_LOAD_IMM` | `AD` | 1 | 0 | `base[A] = (uint64_t)(int64_t)SD`. |
| `0x04` | `OP_LOAD_CONST` | `AD` | 1 | 0 | `base[A] = consts_base[D]` (`TRAP_OOB` if `D >= consts_len`). |
| `0x05` | `OP_ADD_I64` | `ABC` | 1 | 0 | `base[A] = base[B] + base[C]` (wrapping `u64`). |
| `0x06` | `OP_SUB_I64` | `ABC` | 1 | 0 | `base[A] = base[B] - base[C]` (wrapping `u64`). |
| `0x07` | `OP_MUL_I64` | `ABC` | 1 | 0 | `base[A] = base[B] * base[C]` (wrapping `u64`). |
| `0x08` | `OP_DIV_I64` | `ABC` | 1 | 0 | Signed `i64` division: `TRAP_OOB` if `rhs == 0`; `INT64_MIN` if `INT64_MIN / -1`; else `lhs / rhs`. |
| `0x09` | `OP_ADD_F64` | `ABC` | 1 | 0 | IEEE 754 `f64` addition of bit-patterns in `base[B]`, `base[C]`. |
| `0x0A` | `OP_SUB_F64` | `ABC` | 1 | 0 | IEEE 754 `f64` subtraction. |
| `0x0B` | `OP_MUL_F64` | `ABC` | 1 | 0 | IEEE 754 `f64` multiplication. |
| `0x0C` | `OP_DIV_F64` | `ABC` | 1 | 0 | IEEE 754 `f64` division. |
| `0x0D` | `OP_CMP_EQ` | `ABC` | 1 | 0 | `base[A] = (base[B] == base[C]) ? 1 : 0`. |
| `0x0E` | `OP_CMP_LT_I64` | `ABC` | 1 | 0 | `base[A] = ((int64_t)base[B] < (int64_t)base[C]) ? 1 : 0`. |
| `0x0F` | `OP_CMP_LE_I64` | `ABC` | 1 | 0 | `base[A] = ((int64_t)base[B] <= (int64_t)base[C]) ? 1 : 0`. |
| `0x10` | `OP_JMP` | `E` | 1 | 0 | `pc = pc + E` (`TRAP_OOB` if target outside `0..code_len`). |
| `0x11` | `OP_JMP_IF` | `AD` | 1 | 0 | If `base[A] != 0`, `pc = pc + SD` (bounds-checked); else `pc += 1`. |
| `0x12` | `OP_JMP_IF_NOT` | `AD` | 1 | 0 | If `base[A] == 0`, `pc = pc + SD` (bounds-checked); else `pc += 1`. |
| `0x13` | `OP_JMP_BACK` | `E` | 1 | `max(-E, 1)` | Charge `(E < 0) ? -E : 1` fuel, then `pc = pc + E` (bounds-checked). |
| `0x14` | `OP_CALL` | `ABC` | 1 | `4` | Charge `4` fuel; trap `TRAP_OOB` if `B >= func_table_len`, `frame_count >= frames_cap`, `frame_count >= 256`, `A + entry.max_stack_size > regs_left`, or `entry.entry_pc >= code_len`; push `CallFrame(ret_reg = C)`, slide `base_offset += A`, jump to `entry_pc`. |
| `0x15` | `OP_RET` | `ABC` | 1 | 0 | Let `v = base[A]`. If `frame_count == 0`, set `base[0] = v` and exit `STATUS_OK`; else pop `CallFrame`, trap `TRAP_OOB` if `frame.base_offset + frame.ret_reg >= regs_cap`, restore `base_offset`, set `base[frame.ret_reg] = v`, jump to `saved_pc`. |
| `0x16` | `OP_CALL_HOST` | `AD` | 1 | `6` | Invoke `host_fns[D]` at window `base_offset + A` per `[isa.call_host]`. |
| `0x18` | `OP_CTX_PUSH` | `ABC` | 1 | 0 | Push `base[A]` onto `ctx_stack` (`TRAP_OOM` if `ctx_len >= ctx_cap`). |
| `0x19` | `OP_CTX_POP` | `ABC` | 1 | 0 | Pop top of `ctx_stack` into `base[A]` (`TRAP_OOB` if `ctx_len == 0`). |
| `0x1A` | `OP_ARC_ALLOC` | `ABC` | 1 or 2 | `17` | Charge `17` fuel; allocate zeroed `ArcBytes` (`kind = ARC_KIND_BYTES (0)`) of `base[B]` bytes with `DECODE_DROP_MASKS(C != 0)` (`TRAP_OOM` if heap/drop-desc cap exceeded); store pointer in `base[A]`. |
| `0x21` | `OP_ADD_I64_IMM` | `ABC` | 1 | 0 | `base[A] = base[B] + (uint64_t)(int64_t)(int8_t)C`. |
| `0x25` | `OP_MOV2` | `ABC` | 1 | 0 | Overlap-safe 2-slot copy: `(base[A], base[A+1]) = (base[B], base[B+1])`. |
| `0x26` | `OP_REM_I64` | `ABC` | 1 | 0 | Signed `i64` remainder: `TRAP_OOB` if `rhs == 0`; `0` if `INT64_MIN % -1`; else `lhs % rhs`. |
| `0x27` | `OP_BIT_AND` | `ABC` | 1 | 0 | `base[A] = base[B] & base[C]`. |
| `0x28` | `OP_BIT_OR` | `ABC` | 1 | 0 | `base[A] = base[B] \| base[C]`. |
| `0x29` | `OP_BIT_XOR` | `ABC` | 1 | 0 | `base[A] = base[B] ^ base[C]`. |
| `0x2A` | `OP_SHL` | `ABC` | 1 | 0 | `base[A] = base[B] << (base[C] & 63)`. |
| `0x2B` | `OP_SHR` | `ABC` | 1 | 0 | Sign-extending arithmetic right shift by `base[C] & 63`. |
| `0x2C` | `OP_LOAD_FIELD` | `ABC` | 1 | 0 | Read 8-byte slot `C` from `ArcBytes` at `base[B]` into `base[A]` (`TRAP_OOB` if `base[B] == 0`, `kind ∉ {BYTES (0), STRUCT (1)}`, or `(C + 1) * 8 > byte_len`). |
| `0x2D` | `OP_STORE_FIELD` | `ABC` | 1 | 0 | Write `base[A]` into 8-byte slot `C` of `ArcBytes` at `base[B]` (`TRAP_OOB` under same conditions as `OP_LOAD_FIELD`). |
| `0x2E` | `OP_ARRAY_NEW` | `ABC` | 1 or 2 | 0 | Trap `TRAP_OOB` if `B == 0`; allocate empty `ArcArray` (`elem_width = B`) with `DECODE_DROP_MASKS(C != 0)` into `base[A]` (`TRAP_OOM` on cap overflow). |
| `0x2F` | `OP_ARRAY_LOAD` | `ABC`+aux | 2 | 0 | Copy `width` slots from array/slice `B` at `base[C]` (+`offset`) to `base[A..A+width]` (`ARRAY_ACCESS`). |
| `0x30` | `OP_ARRAY_STORE` | `ABC`+aux | 2 | 0 | Copy `width` slots from `base[A..A+width]` into array/slice `B` at `base[C]` (+`offset`) (`ARRAY_ACCESS`). |
| `0x31` | `OP_ARRAY_LEN` | `ABC` | 1 | 0 | Write length (`0` if handle is `0`) of `ArcArray` (`C == 0`) or 2-slot slice (`C != 0`) at `B` into `base[A]`. |
| `0x33` | `OP_ARRAY_PUSH` | `ABC` | 1 | 0 | Trap `TRAP_OOB` if `C == 0` or `base[A]` is non-null non-array; if `base[A] == 0`, lazily allocate POD `ArcArray` (`elem_width = C`, masks `0`); append `base[B..B+C]` (`TRAP_OOM` on cap overflow or width mismatch). |
| `0x34` | `OP_LOAD_STR` | `AD` | 1 | 0 | Unpack word-packed UTF-8 string at `constants[D..]` (`[lbc.str_const]`) into 2-slot `LunaStr` at `base[A..A+1]` (`TRAP_OOB` on OOB/bad UTF-8; `TRAP_OOM` on heap cap). |
| `0x35` | `OP_CMP_EQ_STR` | `ABC` | 1 | 0 | Byte-compare 2-slot `LunaStr` at `B..B+1` and `C..C+1`; write `1` or `0` to `base[A]`. |
| `0x36` | `OP_CMP_EQ_F64` | `ABC` | 1 | 0 | IEEE 754 `==` on `base[B]` and `base[C]`; write `1` or `0` to `base[A]`. |
| `0x37` | `OP_CMP_LT_F64` | `ABC` | 1 | 0 | IEEE 754 `<` on `base[B]` and `base[C]`; write `1` or `0` to `base[A]`. |
| `0x38` | `OP_CMP_LE_F64` | `ABC` | 1 | 0 | IEEE 754 `<=` on `base[B]` and `base[C]`; write `1` or `0` to `base[A]`. |
| `0x39` | `OP_MAP_FIND` | `ABC`+aux | 2 | `1 / step` | Linear scan of entries in `ArcArray` `B` for key `C` (Protocol C); write index or `UINT64_MAX` to `base[A]`. |
| `0x52` | `OP_RETAIN` | `ABC` | 1 | 0 | Increment `ArcHeader.rc` at `base[A]` (no-op if `0` or `IMMORTAL`; sets `IMMORTAL` at `UINT32_MAX`). |
| `0x53` | `OP_RELEASE` | `ABC` | 1 | 0 | Decrement `ArcHeader.rc` at `base[A]`; if `rc` reaches `0`, run `ArcDropObject` (`[mem.arc.drop]`). |
| `0x58` | `OP_CAST` | `ABC` | 1 | 0 | Convert `base[B]` by `CastKind` `C` (`[isa.cast]`, `TRAP_OOB` if `C > 8`) into `base[A]`. |
| `0x59` | `OP_STR_RETAIN` | `ABC` | 1 | 0 | Verify `A + 1 < regs_left`; retain `ArcHeader*` in `base[A]`. |
| `0x5A` | `OP_STR_RELEASE` | `ABC` | 1 | 0 | Verify `A + 1 < regs_left`; release `ArcHeader*` in `base[A]`. |
| `0x5B` | `OP_STR_LEN` | `ABC` | 1 | 0 | Verify `B + 1 < regs_left`; `base[A] = base[B + 1]`. |
| `0x5C` | `OP_STR_CONCAT` | `ABC` | 1 | `54` | Charge `54` fuel; concatenate `LunaStr` `B..B+1` and `C..C+1` into `A..A+1` (`TRAP_OOM` on cap overflow). |
| `0x5D` | `OP_STR_SLICE` | `ABC` | 1 | `21` | Charge `21` fuel; slice `LunaStr` `B..B+1` over `[base[C], base[C+1])` into `A..A+1` (`TRAP_OOB` on bad bounds or non-UTF-8 boundary; `TRAP_OOM` on cap). |

#### `OP_CAST` Conversion Sub-Kinds (`C = 0..=8`) `[isa.cast]`
- `0` (`CAST_I64_TO_F64`): `(double)(int64_t)raw` stored as 64-bit IEEE 754 `f64` bits.
- `1` (`CAST_U64_TO_F64`): `(double)(uint64_t)raw` stored as `f64` bits.
- `2` (`CAST_F64_TO_I64`): `NaN -> 0`; `>= 2^63 -> INT64_MAX`; `<= -2^63 -> INT64_MIN`; else `(uint64_t)(int64_t)d`.
- `3` (`CAST_F64_TO_U64`): `NaN` or `<= 0.0 -> 0`; `>= 2^64 -> UINT64_MAX`; else `(uint64_t)d`.
- `4` (`CAST_TRUNC_I32`): **Sign-extends** low 32 bits to 64 bits: `(uint64_t)(int64_t)(int32_t)(uint32_t)raw`.
- `5` (`CAST_TRUNC_U8`): Zero-extends low 8 bits: `raw & 0xFFu`.
- `6` (`CAST_F64_TO_F32`): Rounds `f64 -> f32 -> f64` (`f64_to_bits((double)(float)bits_to_f64(raw))`), storing a **64-bit `f64` bit-pattern**.
- `7` (`CAST_INT_TO_BOOL`): `(raw != 0) ? 1u : 0u`.
- `8` (`CAST_F64_TO_BOOL`): `(d == d && d != 0.0) ? 1u : 0u`.

### 3.5 Algorithm: `ExecuteCallHost` & Trampoline Re-Anchoring `[isa.call_host]`

`OP_CALL_HOST(A, D)` MUST execute:

1. Charge `6` fuel units (`STATUS_TRAP_FUEL` if `fuel < 6`).
2. If `D >= ctx->host_fns_len`, trap with `STATUS_TRAP_OOB`.
3. **Commit C Locals (Load-Bearing Trampoline Invariant):**
   Store `ctx->pc_idx = (pc + 1) - ctx->code_base`, `ctx->base_offset = base - ctx->regs_base`, and `ctx->fuel = fuel`.
   - **`pc_idx` Invariant:** `ctx->pc_idx` MUST equal `call_host_pc + 1` upon callback entry because `HostRegistry`'s shared C closure trampoline (`lunaria_host_closure_trampoline`) recovers `D` via `(ctx->code_base[ctx->pc_idx - 1] >> 16) & 0xFFFF`.
4. **Invoke Trampoline:** Call `status = ctx->host_fns[D](ctx, ctx->base_offset + A)`.
   - Rust closures in `HostRegistry` MUST execute inside `std::panic::catch_unwind`; any caught panic MUST return `STATUS_TRAP_OOB` without unwinding across `extern "C"`.
5. If `status != STATUS_OK`: set `ctx->pc_idx = pc - ctx->code_base` (faulting `OP_CALL_HOST` PC), set `ctx->status = status`, and return `status`.
6. **Re-Anchor & Re-Validate:**
   1. Verify `ctx->pc_idx < ctx->code_len`, `ctx->base_offset <= ctx->regs_cap`, and `ctx->frame_count <= ctx->frames_cap` (returning `STATUS_TRAP_OOB` on failure).
   2. Reload `code_end = ctx->code_base + ctx->code_len`, `regs_left = ctx->regs_cap - ctx->base_offset`, `base = ctx->regs_base + ctx->base_offset`, `pc = ctx->code_base + ctx->pc_idx`, and `fuel = ctx->fuel`.
   3. Dispatch at `pc`.

---

## 4. Runtime Memory Layouts & Reclamation Algorithms `[mem]`

### 4.1 Intrusive ARC Heap Object Layouts (`64-bit` Target) `[mem.arc.layout]`

All layouts MUST match across `crates/lunaria-vm/src/arc.rs` and `crates/lunaria-vm/csrc/vm_context.h`. `ArcHeap::drop_descs` reserves index `0` for `DropDesc::POD` (`{0, 0}`) and supports up to `65535` distinct non-POD `DropDesc` entries (`1..=u16::MAX`).

1. **`ArcHeader` (Size: `32` bytes, Align: `8` bytes):**
   - `0..4`: `rc: u32` (initial `1`; non-atomic)
   - `4..5`: `kind: u8` (`0` = `BYTES`, `1` = `STRUCT`, `2` = `ARRAY`, `4` = `STRING`)
   - `5..6`: `flags: u8` (`0x02` = `HAS_RC_FIELDS`, `0x04` = `IMMORTAL`, `0x08` = `INLINE_DATA`)
   - `6..8`: `drop_desc_idx: u16` (index into `ArcHeap` `DropDesc` table when `HAS_RC_FIELDS` is set)
   - `8..16`: `_pad: u64`
   - `16..24`: `prev: *mut ArcHeader` (intrusive doubly-linked live list)
   - `24..32`: `next: *mut ArcHeader`
2. **`ArcBytes` (Size: `48` bytes, Align: `16` bytes; backs `BYTES`/`STRUCT` and `STRING`):**
   - `0..32`: `header: ArcHeader`
   - `32..40`: `byte_len: usize`
   - `40..48`: `_pad: usize`
   - `48 .. 48 + byte_len`: inline payload bytes (16-byte aligned).
3. **`ArcArray` (Size: `64` bytes, Align: `8` bytes; backs `[..]T` and `[K]V`):**
   - `0..32`: `header: ArcHeader`
   - `32..40`: `data: *mut u64` (separately allocated slot buffer of `cap * elem_width` `u64` words)
   - `40..44`: `len: u32` (active element/entry count)
   - `44..48`: `cap: u32` (allocated element capacity)
   - `48..52`: `elem_width: u32` (`u64` words per element)
   - `52..56`: `arr_flags: u32`
   - `56..64`: `_pad: u64`
4. **`LunaStr` (2 Virtual Register Slots = `16` bytes):**
   - `slot[0]`: `ptr: u64` (`0` if empty string `""`; else `*mut ArcHeader` of an `ARC_KIND_STRING` `ArcBytes` allocation; all non-empty strings $\ge 1$ byte are heap-allocated).
   - `slot[1]`: `len: u64` (UTF-8 byte length; `0` when `ptr == 0`).

### 4.2 Algorithm: Iterative Worklist `ArcDropObject(heap, root_hdr)` `[mem.arc.drop]`

To prevent native stack overflow when freeing arbitrarily deep object graphs, `drop_object` MUST execute iteratively:

1. Initialize `worklist = [root_hdr]`.
2. While `let Some(hdr) = worklist.pop()`:
   1. Unlink `hdr` from `heap`'s intrusive doubly-linked list (`prev`/`next`) in $O(1)$ and decrement `heap.live_count`.
   2. If `(hdr.flags & ARC_FLAG_HAS_RC_FIELDS) != 0`:
      1. Look up `DropDesc { arc_mask, str_mask }` via `hdr.drop_desc_idx`.
      2. For each child `u64` slot span in `hdr` (the single payload of `ArcBytes`, or each of `0..len` active elements of `ArcArray` at `elem_width` stride):
         - For each bit $k \in 0..64$ set in `arc_mask` or `str_mask`:
           1. Read child pointer `child = slot_base[k] as *mut ArcHeader`.
           2. If `child != null`, `(child.flags & ARC_FLAG_IMMORTAL) == 0`, and `child.rc > 0`:
              decrement `child.rc`; if `child.rc == 0`, push `child` onto `worklist`.
   3. Free `hdr`'s backing buffer (and `ArcArray.data` if non-null) and subtract its exact byte footprint from `heap.allocated_bytes`.

### 4.3 Generational `SlotMap` & Downward `FrameArena` `[mem.handles]`

1. **`HandleKey` (`lunaria-handles/src/handle.rs`):**
   - `#[repr(transparent)] pub struct HandleKey(pub NonZeroU64)` encoded as `((version as u64) << 32) | (index as u64)`.
   - **Parity Invariant:** Occupied slots MUST carry an odd `version` (`version & 1 == 1`, hence `version >= 1`). Releasing a slot increments `version = version.wrapping_add(1)` (even) and pushes `index` onto `free_head`. `Option<HandleKey>` occupies `8` bytes (`0u64` == `None`).
2. **`FrameArena` (`lunaria-handles/src/arena.rs`):**
   - `72`-byte `#[repr(C)]` chained downward-bumping slab allocator (`CHUNK_ALIGNMENT = 16`, `DEFAULT_CAPACITY = 64 KiB`, `DEFAULT_MAX_BYTES = 64 MiB`): `new_ptr = ptr.checked_sub(size)? & !(align - 1)`.
   - `reset()` rewinds back to the initial slab (moving any overflow `ArenaSlab` nodes onto `free_slabs` for reuse), resets `ptr = end`, and increments `generation` without running destructors. Types allocated in `FrameArena` MUST obey the **POD Isolation Invariant** (`DropDesc::is_pod() == true`).

---

## 5. Compiler SSA IR & Dual-Layer Verification Standard `[ir]`

`lunaria-compiler` (`ir/module.rs`) MUST compile every checked non-host function through the following deterministic pipeline, running structural verifiers unconditionally:

1. **Stage 1 — Semantic SSA Lowering & Dead-Block Pruning (`lower_function` $\rightarrow$ `opt::prune_unreachable_blocks`):**
   - Lowers AST into `SemFunc` basic blocks parameterized by typed `ValId` block arguments (no $\phi$-instructions) and prunes unreachable blocks.
2. **Stage 2 — Pre-ARC Semantic Verification (`verify_ir_with_sigs`):**
   - Validates single-definition SSA dominance, block-parameter type/arity matching on all control-flow edges, instruction operand type rules, and valid block terminators.
3. **Stage 3 — Borrow-by-Default Semantic ARC & Post-ARC Re-Verification (`opt::pass_sem_arc` $\rightarrow$ `verify_ir_with_sigs`):**
   - Entry parameters borrow by default (`owned = false`); join-point block parameters carry uniform ownership (`owned = true`). Backward liveness and alias tracing insert `RetainVal` and `DropVal` across splits, loop back-edges, and early returns. `verify_ir_with_sigs` re-runs after ARC insertion to confirm `RetainVal`/`DropVal` target ARC-managed types and CFG integrity holds.
4. **Stage 4 — Word-Slot Expansion & Low-Level Verification (`expand_slots` $\rightarrow$ `opt::finalize_flat_ir` $\rightarrow$ `verify_flat_ir`):**
   - Decomposes `SemFunc` into 64-bit word-level `IrFunc` using exact slot widths:
     - `unit`: `0` slots in signatures (`1` scratch slot only when boxed inside `?unit`);
     - `bool`, `i64`, `f64`, `RefStruct`, `DynArray`, `Map`: `1` slot;
     - `str` (`LunaStr`): `2` slots (`[ptr, len]`);
     - value `struct`: $\max(1, \sum_i \text{slots}(f_i))$ slots (an empty `struct` occupies `1` dummy `I64` slot);
     - `?T` (all optionals in LBC v3, without niche compression): $1 + \max(1, \text{slots}(T))$ slots (`slot[0]` = `0`/`1` tag, `slot[1..]` = payload).
   - `verify_flat_ir` verifies dominance, flattened block-argument arities, and low-level operand types on `IrFunc`.
5. **Stage 5 — RPO Linear-Scan Register Allocation (`regalloc::allocate_regs`):**
   - Orders blocks in Reverse Post-Order, extends live intervals across loop back-edges, pins entry parameter slots at `r0..`, and assigns registers in `0..=255` (emitting compile error `E4001` if register index `255`, `255` struct slots, or `256` module functions are exceeded).
6. **Stage 6 — `.lbc` v3 Bytecode Emission (`emit::emit_function`):**
   - Emits 32-bit instructions, encodes word-packed string constants (`[lbc.str_const]`) and `DropDesc` mask constants (`<= 65534`), records `DebugInfo` line transitions, and appends the IEEE 802.3 CRC32 trailer.

---

## 6. Host Interop, `Pod` Layout Schemas & Standard Library ABI `[ffi]`

### 6.1 Explicit-Padding `Pod` Schema Algorithm (`StructLayoutSchema`) `[ffi.pod]`

To permit zero-copy casting between arena/host buffers and Rust `&[T]` (`bytemuck::Pod` / `NoUninit`) or C structs without uninitialized padding bytes:

1. Given logical fields $[(name_1, size_1, align_1), \dots, (name_n, size_n, align_n)]$:
   1. Every $align_i$ MUST be a power of two (`SchemaError::InvalidAlignment` otherwise).
   2. Initialize `offset = 0`, `max_align = 1`, `pad_idx = 0`.
   3. For each field $i$:
      1. `max_align = max(max_align, align_i)`.
      2. Let `aligned = (offset + align_i - 1) & !(align_i - 1)`.
      3. If `aligned > offset`, insert synthetic padding field `(_pad{pad_idx}, offset, size: aligned - offset, is_padding: true)` and increment `pad_idx`.
      4. Insert logical field `(name_i, aligned, size_i, is_padding: false)` and set `offset = aligned + size_i`.
   4. Let `total_size = (offset + max_align - 1) & !(max_align - 1)` (if `n == 0`, `total_size = 0`).
   5. If `total_size > offset`, append trailing synthetic padding field `(_pad{pad_idx}, offset, size: total_size - offset, is_padding: true)`.
2. Every byte belonging to a field with `is_padding == true` MUST be `0x00` (`validate_zeroed_padding`).

### 6.2 GPU Uniform Slot Packing (`UniformPacking`) `[ffi.uniform]`

Given `PackingRule ∈ { TightC, Metal, Std140 }` and logical fields with `float_slots ∈ { 1, 2, 3, 4 }`:
1. Cursor advance `eff_slots`: `4` when `rule == Metal && float_slots == 3` (`vec3` consumes 4 float slots in Metal), else `float_slots`.
2. Alignment `align_slots`: `1` under `TightC`; under `Std140` and `Metal`, `1` if `eff_slots == 1`, `2` if `eff_slots == 2`, `4` if `eff_slots >= 3`.
3. Logical byte size: `UniformSlot.byte_size` remains `float_slots * 4` (`12` bytes for `vec3`, even under `Metal` where the trailing 4 bytes correspond to a synthetic `_padN` hole in `StructLayoutSchema`).
4. `verify_matches_schema` MUST verify exact logical field count and that both `field.offset == slot.byte_offset` and `field.size == slot.byte_size` hold for every logical field.

### 6.3 Unidirectional C & Go (`cgo`) Host ABI `[ffi.c_abi]`

1. **Ownership Invariant:** Physical memory shared across FFI (`LunariaArena` / `FrameArena`) is owned exclusively by the Rust runtime. Foreign hosts (specifically Go via `cgo`) MUST NOT store Go heap pointers inside VM registers or arena slabs.
2. **Exported C Symbols (`crates/lunaria-ffi/src/c_abi.rs`):**
   - `lunaria_arena_create(capacity: usize) -> *mut LunariaArena`: when `capacity == 0`, creates a chained arena (`64 KiB` initial, growing up to `64 MiB`); when `capacity > 0`, creates a **fixed-capacity** non-growing arena of `capacity` bytes (`max_total_bytes == capacity`).
   - `lunaria_arena_destroy(arena: *mut LunariaArena)`
   - `lunaria_arena_reset(arena: *mut LunariaArena)`
   - `lunaria_arena_used_len(arena: *const LunariaArena) -> usize`
   - `lunaria_arena_capacity(arena: *const LunariaArena) -> usize`
   - `lunaria_alloc_slice(arena: *mut LunariaArena, elem_size: usize, elem_align: usize, count: usize) -> *mut u8` (returns `NULL` on invalid alignment, overflow, or arena cap exhaustion).
   - `lunaria_compute_ui_layout(styles: *const LunariaUiStyle, parents: *const i32, count: usize, viewport_w: f32, viewport_h: f32, out_rects: *mut LunariaLayoutRect) -> i32` (`LUNARIA_OK = 0`, `LUNARIA_ERR_INVALID_ARG = -1`, `LUNARIA_ERR_LAYOUT = -2`; `LunariaUiStyle` is `64` bytes POD, `LunariaLayoutRect` is `16` bytes POD).

### 6.4 `@host fn` Declarations & Standard Library Contracts `[ffi.stdlib]`

1. **`@host fn` Static Validation (`E3015`):** `@host fn` declarations have no body and MUST restrict parameter types to `{ i64, f64, bool, str }` and return type to `{ unit, i64, f64, bool, str }` (emitting `E3015` otherwise).
2. **`lunaria_stdlib` Host Registrations:**
   - **`std.math`:** `f64` intrinsics (`sqrt`, `sin`, `cos`, `tan`, `abs`, `floor`, `ceil`, `pow`, `min`/`max` using IEEE 754 `minNum`/`maxNum` non-`NaN` preference, `__clamp_f64` propagating `NaN` if any argument is `NaN`) and `i64` intrinsics (`__abs_i64` using `wrapping_abs`, `__min_i64`, `__max_i64`, `__clamp_i64`).
   - **`std.io`:** Type-specialized writer callbacks (`__print_{i64,u64,f64,bool,str}`, `__println_{i64,u64,f64,bool,str,empty}`).
   - **`std.fs` (`VfsBackend`):** `std.fs.read_text(path: str) -> str` (returns `""` on `VfsError` and performs lossy UTF-8 replacement on non-UTF-8 bytes), `std.fs.write_text(path: str, data: str) -> bool` (`path` at window slots `0..=1`, `data` at slots `2..=3`), and `std.fs.exists(path: str) -> bool`. `LocalFsVfs` MUST lexically normalize relative path components and reject absolute paths or any `..` component escaping its configured root directory.

---

## Annex A (Informative): Measured Baseline & Scheduled v2 Evolution `[annex]`

> **Non-Normative Note:** This annex summarizes current benchmark measurements and scheduled v2 design proposals for roadmap alignment. Do not treat `[annex.v2]` items as active LBC v3 rules until promoted into numbered normative sections above and [`CORE_SEMANTICS.md`](./CORE_SEMANTICS.md).

### A.1 Reference Benchmark Baseline (`benches/c_vs_luna`) `[annex.bench]`

Measured on Apple M2 Pro (Clang 21 `-O3` vs. `lunaria-vm` `--release`, no JIT):
- **Scalar Loop (`01_int_loop`, 1M Collatz iterations):** C11 `2.307 ms` vs. Lunaria `35.512 ms` (`15.4×`).
- **Call/Return Recursion (`02_fib`, `fib(28)`, 1.028M calls):** C11 `0.893 ms` vs. Lunaria `13.748 ms` (`15.4×`).
- **Multi-Slot Value Struct Calls (`03_struct_loop`, 200k `Vec2` iterations, uninlined):** C11 `0.359 ms` vs. Lunaria `14.694 ms` (`40.9×`).
- **Arena Allocation (`04_arena_struct_200k`):** C11 `malloc`/`free` `2.087 ms` vs. Lunaria `FrameArena` `7.622 ms` (`3.7×`, with $O(1)$ frame reset).

### A.2 Scheduled v2 Proposals & Runtime Refinements `[annex.v2]`

1. **Surface Syntax v2 ([`SYNTAX_V2_CONCEPT.md`](./SYNTAX_V2_CONCEPT.md)):** Transition from `--` / `then` / `do` / `end` to LLM-default `{ ... }` blocks, `//` comments, `struct` (value) vs. `class` (ARC reference), ambiguity-free parenthesized constructors `Type(field: val)` with field defaults, `[T]` / `[K: V]` collections, postfix `T?` (`if let` / `guard let`), and value-semantic `throws` / `try` / `catch`.
2. **Tier-Separated UI & Core Capabilities ([`ARCHITECTURE_BOUNDARIES.md`](./ARCHITECTURE_BOUNDARIES.md)):** Extract `taffy` (`lunaria-ffi::ui`) into an optional headless graphics host crate (`lunaria-host-gfx`), and add four bounded core features: static `using` implicit context parameters + trailing `{}` blocks, `noescape`/ARC closures (`OP_CALL_CLOSURE`), payload algebraic `enum` + expression `match`, and built-in `@pod` / `@arena` attributes (explicitly rejecting user-defined macros, runtime `eval`, trait-bound solvers, and VM-baked VDOMs).
3. **Backend Refinements:**
   - True narrow-byte field packing (`f32`, `u32`, `i32`, `u8`) inside `@pod struct` buffers matching `[ffi.pod]` bit-for-bit;
   - `ArcHeader` / `ArcBytes` padding compaction (`48 B -> <= 32 B`) and extended `DropDesc` masks (`> 64` slots);
   - Idle-frame cycle detection / instance heap teardown for self-capturing escaping UI closures;
   - Small-function inlining and stack-slot spilling beyond the 256-register (`u8`) frame window.
