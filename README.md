# Lunaria Annua

[![CI](https://github.com/earmer/LunariaAnnua/actions/workflows/ci.yml/badge.svg)](https://github.com/earmer/LunariaAnnua/actions/workflows/ci.yml)

Programming language and 32-bit register bytecode VM for high-refresh graphics,
dual-host (Rust / Go) zero-copy interop, and sub-millisecond on-device hot
compilation. The architecture whitepaper is [`SPECIFICATION.md`](./SPECIFICATION.md).

## Toolchain

Rust **stable** (edition 2024, MSRV 1.85) plus a system C99 compiler (Clang /
GCC, invoked automatically by `cc` in `lunaria-vm/build.rs`). `rust-toolchain.toml`
pins the required Rust channel and components.

```sh
rustup show                                            # verify active toolchain
cargo build                                            # build all workspace crates
cargo test --workspace                                 # run all tests
cargo clippy --workspace --all-targets -- -D warnings  # lint check
cargo fmt --all -- --check                             # formatting check
```

## Workspace Layout

The workspace uses `members = ["crates/*"]` and consists of 7 crates:

```text
crates/
  lunaria-handles/   Dependency-free SlotMap HandleKey (RID / weak ?T) + downward FrameArena
  lunaria-vm/        32-bit register VM, C99 musttail dispatch kernel, ARC heap, .lbc codec, HostRegistry
  lunaria-syntax/    Zero-allocation lexer, Odin-style single-pass parser, flat AST arena, JSON diagnostics
  lunaria-compiler/  Multi-file resolver, type/capability checker, single SSA IR pipeline (lower/opt/regalloc/emit) + unified ARC elision/release
  lunaria-ffi/       bytemuck::Pod StructLayoutSchema, GPU UniformPacking (TightC/Metal/Std140), 64B LunariaUiStyle + Taffy bridge, C ABI
  lunaria-stdlib/    Host bindings (`host.rs` for `std.math`/`std.io`/`std.fs`), VFS (`vfs.rs`: `VfsBackend`/`MemoryVfs`/`LocalFsVfs`), `math.rs`, and `HotReloadRuntime` (`runtime.rs`)
  lunaria-cli/       `lunac` CLI (`lunac build`, `lunac run`) and HotReloadRuntime wiring
```

## CLI (`lunac`)

```sh
cargo run -p lunaria-cli -- build path/to/main.luna -o out.lbc
cargo run -p lunaria-cli -- build path/to/main.luna -o out.lbc --strip   # omit .lbc DebugInfo (0 extra bytes)
cargo run -p lunaria-cli -- build path/to/main.luna -o out.lbc --json    # compact JSON diagnostics/report
cargo run -p lunaria-cli -- run path/to/main.luna
cargo run -p lunaria-cli -- run path/to/main.luna --fuel 100000 --json
```

By default, `lunac build` and `lunac run` print human-readable compiler
diagnostics with file path, `line:col`, source line snippet, and caret markers;
pass `--json` for compact JSON output. On runtime traps, `lunac run` prints a
formatted stack trace (`at mod.fn (file:line)` with debug info, or
`at fn#N (+0xXXXX)` when stripped), and includes structured `frames` in `--json`
mode.

## Module System & Language Features

- **Multi-file relative `import`**: `import helper` or `import sub.mod` resolves
  relative `.luna` files from the importing file's directory, enforces `pub`
  visibility across modules (`pub fn`, `pub struct`, `pub const`), supports
  qualified `mod.fn(...)` / `mod.Struct` / `mod.CONST`, and reports missing
  files or cyclic imports.
- **Built-in `std.*` namespaces**: `import std.math`, `import std.io`, and
  `import std.fs` bind directly to standard library host functions (fake
  `std.ui`/`std.fs` stubs have been removed).
- **Single-`.lbc` linking**: `lunac build` and `lunac run` lower and link all
  reachable user modules into a single `.lbc` `Module` through the SSA IR
  pipeline with namespaced function symbols.
- **Scalar casts (`expr as T`)**: Explicit casts across scalar numeric types.
- **Branch chaining**: chain conditions with `elseif`; a same-line `else if`
  reports E1068 pointing at the `if` token, while `else` followed by a
  newline and `if` is a nested statement inside the `else` branch (each
  `if` keeps its own `end`).
- **Strings (`str`) & compile-time `f"..."` formatting**:
  - 2-slot `LunaStr` (inline SSO up to 14 bytes; `>14`-byte heap strings are
    ARC-tracked and reclaimed via SSO-safe `StrRetain`/`StrRelease`).
  - Core string ops: `s.len()` / `s.len` (byte length `i64`), `a + b`
    concatenation, and UTF-8-safe `s.slice(start, end)`.
  - Compile-time `f"..."` formatted strings (plain `"..."` stays strictly
    literal): `{{`/`}}` escapes, arbitrary inline `{expr}`, and statically
    validated `{expr:spec}` (width, fill/align `<`/`>`/`^`, zero-pad `0`, float
    precision `.N`, integer bases `x`/`X`/`b`/`o`, alternate `#`), lowered to a
    single-buffer builder (`FmtNew`/`FmtPush`/`FmtFinish`) with zero runtime
    format-string parsing.

## Stdlib & Host API

### `.luna` Standard Library Surface

- **`std.math`** (unsuffixed ops; `abs`/`min`/`max`/`clamp` statically dispatch on `i64` or `f64`):
  - `pub struct Vec2 { x: f32, y: f32 }`
  - `pub fn abs(x: i64 | f64) -> i64 | f64`
  - `pub fn min(a: i64 | f64, b: i64 | f64) -> i64 | f64`
  - `pub fn max(a: i64 | f64, b: i64 | f64) -> i64 | f64`
  - `pub fn clamp(x: i64 | f64, lo: i64 | f64, hi: i64 | f64) -> i64 | f64`
  - `pub fn sqrt(x: f64) -> f64`, `sin`, `cos`, `tan`, `floor`, `ceil`, `pow(x: f64, y: f64) -> f64`
- **`std.io`** (compile-time static type dispatch to internal `std.io.__print_*` / `std.io.__println_*` host symbols):
  - `pub fn print(v: <any scalar> | str)`
  - `pub fn println()` / `pub fn println(v: <any scalar> | str)`
- **`std.fs`** (host-injected VFS via `VfsBackend` — `MemoryVfs` / `LocalFsVfs` — registered with `lunaria_stdlib::register_fs(&mut registry, vfs)`):
  - `pub fn read_text(path: str) -> str`
  - `pub fn write_text(path: str, data: str) -> bool`
  - `pub fn exists(path: str) -> bool`
- **Custom host functions (`@host fn`)**:
  - Annotate any extern declaration with `@host`:
    ```luna
    @host
    fn host_add(a: i64, b: i64) -> i64
    ```
  - Parameter and return types are validated at declaration time (supporting
    scalars, `bool`, `void`, and 2-slot `str` via `HostCall::arg_str` /
    `HostCall::ret_str`). Lowers directly to `OP_CALL_HOST` referencing
    `"host_add"` in the `.lbc` `host_imports` table.

### Rust Embedding API

```rust
use lunaria_cli::new_hot_reload_runtime;
use lunaria_stdlib::runtime::Capabilities;

let mut rt = new_hot_reload_runtime(); // HotReloadRuntime::with_stdlib(LunariaCompiler)
rt.register_host_fn("host_add", |call| {
    let a = call.arg_i64(0)?;
    let b = call.arg_i64(1)?;
    call.ret_i64(a + b)
});

rt.compile_module("demo", source, Capabilities::default())?;
let res = rt.execute("demo", 0)?;
```

For direct VM embedding without `HotReloadRuntime`, populate a
`lunaria_vm::HostRegistry` (via `register_stdlib(&mut registry)` and/or
`registry.register("name", |call| ...)`), then call `vm.bind_hosts(&registry)`
before `vm.run(entry_pc)`.

## Trust Model, `.lbc` Format & Diagnostics

- **`.lbc` v2 format & integrity**: `LBC_VERSION = 2` supports
  `LBC_FLAG_HAS_HOST_IMPORTS` and `LBC_FLAG_HAS_DEBUG_INFO`. When debug info is
  enabled (default), `.lbc` embeds a compact `DebugInfo` section (relative file
  paths, module-qualified function names, and a ULEB128 + zigzag RLE/delta
  PC-to-line table); `--strip` omits it completely with 0 extra bytes. Every
  `.lbc` binary ends with a 4-byte IEEE 802.3 CRC32 checksum verified on
  `Module::decode`.
- **Zero-overhead runtime stack traces**: `Vm::stack_trace()` returns a
  `StackTrace` (`Vec<StackFrame>`) constructed strictly on cold trap exits
  (zero instructions added to VM hot paths), and `HotReloadRuntime` populates
  `ExecutionResult.stack_trace` when `status != VmStatus::Ok`.
- **Resource limits & measured `u64` fuel**: `fuel` is `u64` everywhere.
  `lunac run` defaults to `u64::MAX` (unlimited unless `--fuel <n>` is passed);
  embedders default to `VmConfig::default().initial_fuel = 1_000_000`.
  Back-edges charge the loop-body instruction count (1 fuel/ALU op aggregated
  on back-edges, zero per-ALU overhead), while calls and heavy ops
  (`OP_CALL`/`OP_MAP_GET`/`OP_CALL_HOST`/`OP_ARC_ALLOC`/`OP_MAP_NEW`/
  `OP_MAP_INSERT`/`OP_STR_SLICE`/`OP_STR_CONCAT`/`OP_FMT_FINISH`) charge
  measured ns/op weights. `VmConfig` also enforces `max_heap_bytes` (ARC heap
  cap, default 64 MiB), `arena_max_bytes` (FrameArena cap, default 64 MiB),
  `regs_cap`, and `MAX_CALL_DEPTH`.
- **Static lifecycle guards**: The compiler checks `@no_alloc`,
  `@readonly_append`, and `@transactional` annotations, plus FrameArena POD
  isolation.
- **Not implemented**: There is no `Capability::Sandbox` runtime isolation layer
  and no standalone bytecode verifier; `.lbc` bytecode is expected to come from
  the trusted `lunaria-compiler` pipeline.

## Contributing

All changes, including those made by maintainers, must be proposed on a topic
branch and merged through a pull request to `main`. See
[`CONTRIBUTING.md`](./CONTRIBUTING.md).

## License

Lunaria Annua is free software licensed under the GNU General Public License,
version 3 or later (`GPL-3.0-or-later`). See [`LICENSE`](./LICENSE).
