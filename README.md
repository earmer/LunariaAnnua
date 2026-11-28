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
  lunaria-stdlib/    Host bindings for std.math / std.io, HotReloadRuntime, plus Rust-side math/bytes/ui/gfx/data support modules
  lunaria-cli/       `lunac` CLI (`lunac build`, `lunac run`) and HotReloadRuntime wiring
```

## CLI (`lunac`)

```sh
cargo run -p lunaria-cli -- build path/to/main.luna -o out.lbc
cargo run -p lunaria-cli -- run path/to/main.luna
cargo run -p lunaria-cli -- run path/to/main.luna --fuel 100000 --json
```

## Module System

- **Multi-file relative `import`**: `import helper` or `import sub.mod` resolves
  relative `.luna` files from the importing file's directory, type-checks across
  modules (`pub` visibility, qualified `mod.fn(...)` / `mod.Struct`), and reports
  missing files or cyclic imports.
- **Built-in `std.*` namespaces**: `import std.math` and `import std.io` bind
  directly to standard library host functions.
- **Single-`.lbc` linking**: `lunac build` and `lunac run` lower and link all
  reachable user modules into a single `.lbc` `Module` through the SSA IR
  pipeline with namespaced function symbols.

## Stdlib & Host API

### `.luna` Standard Library Surface

- **`std.math`** (unsuffixed `f64` math operations + `Vec2`):
  - `pub struct Vec2 { x: f32, y: f32 }`
  - `pub fn sqrt(x: f64) -> f64`
  - `pub fn sin(x: f64) -> f64`
  - `pub fn cos(x: f64) -> f64`
  - `pub fn tan(x: f64) -> f64`
  - `pub fn abs(x: f64) -> f64`
  - `pub fn floor(x: f64) -> f64`
  - `pub fn ceil(x: f64) -> f64`
  - `pub fn pow(x: f64, y: f64) -> f64`
  - `pub fn min(x: f64, y: f64) -> f64`
  - `pub fn max(x: f64, y: f64) -> f64`
- **`std.io`** (compile-time static type dispatch to internal `std.io.__print_*` / `std.io.__println_*` host symbols):
  - `pub fn print(v: i64 | f64 | bool | str)`
  - `pub fn println()` / `pub fn println(v: i64 | f64 | bool | str)`
- **Custom host functions (`@host fn`)**:
  - Annotate any extern declaration with `@host`:
    ```luna
    @host
    fn host_add(a: i64, b: i64) -> i64
    ```
  - Lowers directly to `OP_CALL_HOST` referencing `"host_add"` in the `.lbc`
    `host_imports` table.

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

## Trust Model & Resource Caps

- **`.lbc` integrity**: Every `.lbc` binary ends with a 4-byte IEEE 802.3 CRC32
  checksum verified on `Module::decode`.
- **Resource limits**: `VmConfig` enforces `initial_fuel` (decremented on
  `JMP_BACK` and `CALL`), `max_heap_bytes` (ARC heap cap, default 64 MiB),
  `arena_max_bytes` (FrameArena cap, default 64 MiB), `regs_cap`, and
  `MAX_CALL_DEPTH`.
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
