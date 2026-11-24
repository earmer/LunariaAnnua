# Lunaria Annua (`.luna`) Test Fixture Suite

This directory contains a progressive syntax and semantics test suite for the Lunaria Annua (`.luna`) language, aligned with `SPECIFICATION.md` (v1.2).

## Fixture Matrix

| Fixture | Features Covered | Expected Compile Result | Expected Runtime Result (`main() -> i64`) |
| :--- | :--- | :--- | :--- |
| `01_basics.luna` | `let`/`var`, primitives (`bool`, `u8`, `i32`, `i64`, `f32`, `f64`), 14B SSO vs heap `str`, `if/elseif/else/end`, `while/do/end`, `for .. in .. do/end`, functions, recursion | Pass | `207` |
| `02_structs_and_enums.luna` | Value `struct` (`#[repr(C)]`, auto explicit `_pad` for `bytemuck::Pod`), `ref struct` (ARC heap), `enum` + `match`, `arena struct` (Frame Arena POD) | Pass | `31` |
| `03_collections_and_slices.luna` | `[]T` (16B slice view), `[..]T` (ARC dynamic array), `[K]V` (ARC hash map), sub-slicing, iteration, `.get()` optional lookup | Pass | `513` |
| `04_errors_and_optionals.luna` | `?T` optional (`nil`, `if opt \|v\| then`, `??`), `!T` error union (`err(...)`, `try`, `catch`), reverse-order ARC cleanup (`processScope`) on early-return error paths | Pass | `8629` |
| `05_closures_and_arc.luna` | Capturing closures, `nfFirstWrite`, `isCursor` immutable borrow, `isLastReadImpl` last-read sink/move (`=sink` / `=wasMoved`), `weak ?T` + `weak(obj)` + `WEAK_UPGRADE` (alive & dead) | Pass | `180` |
| `06_declarative_ui_and_capabilities.luna` | Trailing `do ... end` declarative UI blocks (`CTX_PUSH`/`CTX_POP`), chained modifiers, `@no_alloc`, `@readonly_append`, `@transactional`, `@sandbox` | Pass (active code); **Fail** for each commented `NEGATIVE_TEST[...]` block | `30` (with stubbed `std.ui` / `std.math`) |
| `07_cross_file/` (`math_utils.luna`, `models.luna`, `main.luna`) | Cross-file `import`, `pub` visibility, module-private helpers, qualified calls (`math_utils.lerp_f32`, `models.Point2D`) | Pass | `125` |

### Negative Compile Tests in `06_declarative_ui_and_capabilities.luna`

Each `// NEGATIVE_TEST[<id>]:` block at the bottom of `06_declarative_ui_and_capabilities.luna` is commented out so the file itself compiles cleanly; compiler test harnesses should uncomment or extract each block and assert a compile-time error:

1. `no_alloc_violation`: Heap allocation (`[1, 2, 3]` -> `[..]i64`) inside a `@no_alloc` function.
2. `arena_holds_arc`: `arena struct` containing an ARC heap field (`[..]i64`).
3. `arena_escape_to_ref`: `arena struct` stored as a field inside a persistent `ref struct`.
4. `readonly_append_mutation`: `@readonly_append` function calling a `@transactional` mutating function.

---

## Syntax & Semantic Conventions (Clarifications Beyond `SPECIFICATION.md`)

Where `SPECIFICATION.md` left minor surface syntax details open, this fixture suite adopts the following clean, orthogonal conventions:

1. **Bindings & Mutability:**
   - `let name: T = expr` declares an immutable binding (eligible for `isCursor` borrowing).
   - `var name: T = expr` declares a mutable binding.
   - Type annotations may be omitted when inferable from the initializer (`let x = 10`).
   - Mutable function parameters use `var` (e.g., `fn commit_counter(var current: i64, delta: i64) -> i64`).
2. **Blocks vs. Literals:**
   - Control flow and functions always close with `end`: `fn ... do ... end`, `if ... then ... elseif ... then ... else ... end`, `while ... do ... end`, `for ... in ... do ... end`, `match ... do ... end`.
   - Curly braces `{}` are reserved strictly for `struct` / `ref struct` / `arena struct` / `enum` definitions, struct literals (`Type { field: val }`), and `[K]V` map literals (`{ "k": v }`).
3. **Struct / Arena / Reference Declarations:**
   - `struct Name { ... }` — value POD type (`#[repr(C)]`, auto-padded).
   - `ref struct Name { ... }` — ARC-managed heap reference type.
   - `arena struct Name { ... }` — `FrameArena` downward-bump POD type.
   - Methods use `fn Type.method(self, ...) -> Ret do ... end`.
4. **Optionals, Weak Refs & Errors:**
   - Optional unwrap: `if opt |val| then ... end` (same syntax for `weak ?T` upgrade via `WEAK_UPGRADE`).
   - Weak reference creation: `weak(obj)` produces `weak ?T`.
   - Null coalescing: `opt ?? fallback`.
   - Error creation: `err("message")`; propagation: `try expr`; handling: `expr catch fallback` or `expr catch |e| do ... end`.
5. **Logical & Cast Operators:**
   - Keyword boolean operators `and`, `or`, `not` (matching Lua/Odin readability).
   - Explicit numeric casts use `expr as T`.
6. **Modules & Visibility:**
   - `import std.ui` (standard library) and `import math_utils` (sibling `.luna` file).
   - Declarations are module-private by default; `pub` exports functions, structs, and enums.
   - Imported symbols are accessed via qualified module names (`math_utils.lerp_f32`).
7. **Named Arguments & Trailing UI Blocks:**
   - Declarative UI components accept named arguments with `=` (`ui.Column(spacing = 8.0)`), chain inline modifiers (`.size(w, h).pad(16.0)`), and attach children in a zero-closure trailing `do ... end` block.
8. **Capability Annotations:**
   - Prefix functions with `@no_alloc`, `@readonly_append`, `@transactional`, or `@sandbox` on the line above `fn`.
