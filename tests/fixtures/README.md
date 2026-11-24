# Lunaria Annua (`.luna`) Test Fixture Suite

This directory contains a progressive syntax and semantics test suite for the Lunaria Annua (`.luna`) language, conforming strictly to the finalized 4 orthogonal syntax rules.

## Fixture Matrix

| Fixture | Features Covered | Expected Compile Result | Expected Runtime Result (`main() -> i64`) |
| :--- | :--- | :--- | :--- |
| `01_basics.luna` | `let`/`var`, primitives (`bool`, `u8`, `i32`, `i64`, `f32`, `f64`), 14B SSO vs heap `str`, `if/elseif/else/end`, `while/do/end`, `for .. in .. do/end`, functions, recursion | Pass | `207` |
| `02_structs_and_enums.luna` | Value `struct ... end` (`#[repr(C)]`, auto explicit `_pad` for `bytemuck::Pod`), `ref struct ... end` (ARC heap), `interface ... end`, receiver methods `fn (v: Vec2) dot(...)`, `enum ... end` + `match` / `case .Variant =>`, `arena struct ... end` (Frame Arena POD) | Pass | `31` |
| `03_collections_and_slices.luna` | `[]T` (16B slice view), `[..]T` (ARC dynamic array), `[K]V` (ARC hash map `{ key = value }`), sub-slicing, iteration, `.get()` optional lookup | Pass | `513` |
| `04_errors_and_optionals.luna` | `?T` optional (`nil`, `if opt \|v\| then`, `??`), `!T` error union (`err(...)`, `try`, `catch \|err\| do ... end`), reverse-order ARC cleanup (`processScope`) on early-return error paths | Pass | `8629` |
| `05_closures_and_arc.luna` | Capturing closures (`fn(x: i64) -> i64 ... end` and `\|x\| do ... end`), `nfFirstWrite`, `isCursor` immutable borrow, `isLastReadImpl` last-read sink/move (`=sink` / `=wasMoved`), `weak ?T` + `weak(obj)` + `WEAK_UPGRADE` (alive & dead) | Pass | `180` |
| `06_declarative_ui_and_capabilities.luna` | Canonical `SandboxPanel.view` (`HaloUniforms`, `LoadState`, `catch \|err\| do ... end`, `match ... case .Idle => ... end`, `ui.Portal(mode = .CloudPopup)... do ... end`), trailing `do ... end` declarative UI blocks (`CTX_PUSH`/`CTX_POP`), chained modifiers, `@no_alloc`, `@readonly_append`, `@transactional`, `@sandbox` | Pass (active code); **Fail** for each commented `NEGATIVE_TEST[...]` block | `30` (with stubbed `std.ui` / `std.math`) |
| `07_cross_file/` (`math_utils.luna`, `models.luna`, `main.luna`) | Cross-file `import`, `pub` visibility, module-private helpers, qualified calls (`math_utils.lerp_f32`, `models.Point2D`) | Pass | `125` |

### Negative Compile Tests in `06_declarative_ui_and_capabilities.luna`

Each `-- NEGATIVE_TEST[<id>]:` block at the bottom of `06_declarative_ui_and_capabilities.luna` is commented out so the file itself compiles cleanly; compiler test harnesses should uncomment or extract each block and assert a compile-time error:

1. `no_alloc_violation`: Heap allocation (`[1, 2, 3]` -> `[..]i64`) inside a `@no_alloc` function.
2. `arena_holds_arc`: `arena struct` containing an ARC heap field (`[..]i64`).
3. `arena_escape_to_ref`: `arena struct` stored as a field inside a persistent `ref struct`.
4. `readonly_append_mutation`: `@readonly_append` function calling a `@transactional` mutating function.

---

## Finalized 4 Syntax Rules & Conventions

1. **Rule 1 — `end` closes all blocks and declarations (NEVER `{}`):**
   - Type declarations: `struct Name ... end`, `ref struct Name ... end`, `arena struct Name ... end`, `enum Name ... end`, `interface Name ... end`.
   - Functions & methods: `fn name(a: i32) -> i32 ... end` and receiver method syntax `fn (panel: SandboxPanel) view(dt: f32) -> !ui.SlotNode ... end`.
   - Control flow: `if ... then ... elseif ... then ... else ... end`, `while ... do ... end`, `for x in xs do ... end`.
   - Pattern matching: `match expr` with `case .Idle => ...`, `case .Loading(progress) => ...`, `case .Ready(img) => ...` closed by `end`.
   - Error handling blocks: `catch |err| do ... end`.
   - Closures: `fn(x: i32) -> i32 ... end` or `|x| do ... end`.
2. **Rule 2 — `{}` is ONLY for pure data construction:**
   - Struct literals: `Type{ field = value, ... }` (always `=`, never `:`).
   - Map literals (`[K]V`): `{ key = value, ... }` (always `=`, never `:`).
3. **Rule 3 — `[]` is ONLY for contiguous array/slice construction and collection type declarations:**
   - Slice/array literals: `let quick_tags: []str = ["cyber", "neon", "rain"]`.
   - Type declarations: `[]T` (slice view), `[..]T` (dynamic array), `[K]V` (hash map).
4. **Rule 4 — `()` is ONLY for function/component calls & named/positional arguments; trailing child trees strictly use `do ... end`:**
   - Named arguments and chained modifiers: `ui.Portal(mode = .CloudPopup).shader(panel.halo_shader, uniforms) do ... end`, `ui.Column(gap = 12).pad(16) do ... end`.
   - Leading-dot enum shorthand: `.Idle`, `.CloudPopup`, `.Cover`.
   - Line comments use `--`.
5. **Additional Conventions:**
   - Bindings: `let` (immutable, `isCursor`-eligible), `var` (mutable; also for mutable parameters).
   - Optionals & weak refs: `if opt |val| then ... end`, `weak(obj)`, `opt ?? fallback`.
   - Errors: `err("message")`, `try expr`, `expr catch fallback`, `expr catch |err| do ... end`.
   - Logical operators: `and`, `or`, `not`; explicit casts: `expr as T`.
   - Modules & visibility: `import std.ui`, `import math_utils`, private by default, `pub` to export.
   - Capability annotations: `@no_alloc`, `@readonly_append`, `@transactional`, `@sandbox` on the line above `fn`.
