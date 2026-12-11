# Lunaria Language Standard — `[CORE]` Execution Semantics

**Status:** Normative Living Standard (`[CORE]` Baseline)
**Companion System Standard:** [`SPECIFICATION.md`](./SPECIFICATION.md) (VM, `.lbc` v3, SSA Pipeline, Host ABI)
**Verification Harness:** `crates/lunaria-compiler/tests/oracle_diff` (`Oracle == VM` differential equivalence)

---

## 0. Conformance & Notational Conventions `[conformance]`

1. The key words **MUST**, **MUST NOT**, **REQUIRED**, **SHALL**, **SHALL NOT**, **SHOULD**, **MAY**, and **OPTIONAL** in this document are to be interpreted as described in RFC 2119.
2. This document defines observable static validation and dynamic execution outcomes for the single-module, host-free `[CORE]` subset of Lunaria. It deliberately omits virtual-machine register windows, bytecode opcodes, and heap header layouts (which are specified in [`SPECIFICATION.md`](./SPECIFICATION.md)).
3. **Agentic Traceability Rule:** Every normative clause carries a stable bracketed identifier (for example, `[eval.binary.coalesce]`). Compiler passes, VM handlers, and conformance tests SHOULD cite these identifiers in comments and failure messages. Known divergences in the current LBC v3 compiler/oracle implementation are cataloged normatively in §6 (`[errata.lbc_v3]`).
4. **Algorithmic Notation (ECMA-262 / WHATWG Style):**
   - Runtime evaluation steps return a **Completion Record** (`[completion]`):
     - `Normal(v)` — normal evaluation yielding value `v` (or `empty` for statements).
     - `Return(v)` — abrupt function return carrying value `v`.
     - `Break` — abrupt loop exit.
     - `Continue` — abrupt loop iteration advance.
     - `Trap(k)` — unrecoverable deterministic fault where `k ∈ { TrapOob, TrapFuel, TrapOom }`.
   - **`? op` Shorthand (ReturnIfAbrupt):** Writing `let x = ? Evaluate(e)` means:
     1. Let `c` be the Completion Record of `Evaluate(e)`.
     2. If `c` is `Normal(v)`, bind `x` to `v` and proceed to the next step.
     3. Otherwise (`c` is `Return`, `Break`, `Continue`, or `Trap`), immediately abort the current algorithm and return `c` unchanged.
   - **`! op` Shorthand (Infallible Step):** Writing `let x = ! DefaultValue(T)` asserts that the abstract operation MUST return `Normal(v)` and unwraps `v`.

---

## 1. Program Scope, Grammar & Static Diagnostics `[scope]`

### 1.1 Module & Entry Point `[scope.entry]`

1. A conforming `[CORE]` compilation unit MUST consist of exactly one UTF-8 `.luna` source module.
2. To execute as a standalone `[CORE]` program (and under `oracle_diff`), the module MUST declare a public, zero-parameter function `pub fn main() -> R` (where omitting `-> R` denotes `R = unit`, and `R` is a scalar or `unit` type). *(Library modules compiled via `compile_source` or invoked with `lunac run --entry <fn>` MAY omit `pub fn main()`.)*
3. A conforming runtime MUST reclaim all managed allocations created during execution such that live managed object count equals `0` upon termination of `main`.

### 1.2 Lexical Grammar `[grammar.lex]`

1. **Trivia:** ASCII whitespace (`' '`, `'\t'`, `'\r'`, `'\n'`), single-line comments (`--` or `//` to `'\n'` or `EOF`), and **nested** block comments (`/* ... */`, tracking nesting depth; unterminated block comment emits `E0001`).
2. **Reserved Keywords (42):**
   `let`, `var`, `const`, `fn`, `struct`, `ref`, `enum`, `interface`, `match`, `case`, `if`, `then`, `else`, `elif`, `elseif`, `while`, `for`, `in`, `do`, `end`, `return`, `break`, `continue`, `try`, `catch`, `import`, `as`, `pub`, `weak`, `inline`, `true`, `false`, `nil`, `and`, `or`, `not`.
   *(All 42 keywords are lexically reserved even when their constructs lie outside `[CORE]`.)*
3. **Identifiers (`Ident`):** `[A-Za-z_][A-Za-z0-9_]*` excluding reserved keywords above.
4. **Integer Literals (`IntLit`):**
   - Decimal `[0-9][0-9_]*`, hexadecimal `0[xX][0-9a-fA-F_]+`, binary `0[bB][01_]+`, or octal `0[oO][0-7_]+` (missing radix digits emit `E0005`).
   - Magnitude MUST fit in `0 ..= 9_223_372_036_854_775_807` (`i64::MAX`); larger magnitudes emit `E0004` (note `-` is a prefix unary operator, so `-9223372036854775808` overflows `IntLit` before unary negation).
5. **Floating-Point Literals (`FloatLit`):**
   - Decimal digits (`_` separators allowed) followed by `'.' [0-9][0-9_]*` (a trailing dot not followed by an ASCII digit, such as `1.len`, lexes as `IntLit` followed by `.`) and/or exponent `[eE][+-]?[0-9_]+` (malformed float emits `E0003`).
6. **String Literals (`StrLit`):**
   - `"..."` enclosed on a single physical line (raw `'\n'` or `EOF` before closing `"` emits `E0008`; invalid UTF-8 emits `E0006`).
   - Permitted escape sequences are strictly `\n` (`0x0A`), `\r` (`0x0D`), `\t` (`0x09`), `\\` (`0x5C`), `\"` (`0x22`), and `\0` (`0x00`); any other `\c` escape emits `E0007`.

### 1.3 Syntactic EBNF Grammar of `[CORE]` `[grammar.ebnf]`

```ebnf
Module        ::= (";" | Item)* EOF
Item          ::= (ConstDecl | StructDecl | FnDecl) ";"?

ConstDecl     ::= "pub"? "const" Ident (":" Type)? "=" Expr
StructDecl    ::= "pub"? "ref"? "struct" Ident (FieldDecl ("," | ";")?)* "end"
FieldDecl     ::= "pub"? Ident ":" Type
FnDecl        ::= "pub"? "fn" Ident "(" ParamList? ")" ("->" Type)? Block "end"
ParamList     ::= Param ("," Param)* ","?
Param         ::= "var"? Ident ":" Type

Type          ::= "unit" | "void" | "bool" | "i64" | "f64" | "str"
                | Ident
                | "?" Type
                | "[" ".." "]" Type
                | "[" Type "]" Type

Block         ::= (";" | Stmt)*
Stmt          ::= ( VarDecl
                  | AssignStmt
                  | IfStmt
                  | WhileStmt
                  | "return" Expr?
                  | "break"
                  | "continue"
                  | Expr ) ";"?

VarDecl       ::= ("let" | "var" | "const") Ident (":" Type)? ("=" Expr)?
AssignStmt    ::= PostfixExpr ("=" | "+=" | "-=" | "*=" | "/=" | "%=") Expr
IfStmt        ::= "if" Expr ("|" Ident "|")? "then" Block
                  (("elif" | "elseif") Expr ("|" Ident "|")? "then" Block)*
                  ("else" Block)? "end"
WhileStmt     ::= "while" Expr "do" Block "end"

Expr          ::= CoalesceOrExpr
CoalesceOrExpr::= AndExpr (("??" | "or" | "||") AndExpr)*
AndExpr       ::= EqExpr (("and" | "&&") EqExpr)*
EqExpr        ::= RelExpr (("==" | "!=") RelExpr)*
RelExpr       ::= BitOrExpr (("<" | "<=" | ">" | ">=") BitOrExpr)*
BitOrExpr     ::= BitXorExpr ("|" BitXorExpr)*
BitXorExpr    ::= BitAndExpr ("^" BitAndExpr)*
BitAndExpr    ::= ShiftExpr ("&" ShiftExpr)*
ShiftExpr     ::= AddExpr (("<<" | ">>") AddExpr)*
AddExpr       ::= MulExpr (("+" | "-") MulExpr)*
MulExpr       ::= UnaryExpr (("*" | "/" | "%") UnaryExpr)*
UnaryExpr     ::= ("-" | "not" | "!" | "~") UnaryExpr | CastExpr
CastExpr      ::= PostfixExpr ("as" Type)*
PostfixExpr   ::= PrimaryExpr ("." Ident | "[" Expr "]" | "(" ArgList? ")")*
ArgList       ::= Expr ("," Expr)* ","?
PrimaryExpr   ::= IntLit | FloatLit | StrLit | "true" | "false" | "nil"
                | Ident
                | Ident "{" FieldInitList? "}"
                | "[" ExprList? "]"
                | "{" MapEntryList? "}"
                | "(" Expr ")"
FieldInitList ::= FieldInit ("," FieldInit)* ","?
FieldInit     ::= Ident ("=" Expr)?
MapEntryList  ::= (Expr "=" Expr) ("," Expr "=" Expr)* ","?
ExprList      ::= Expr ("," Expr)* ","?
```

> **Grammar Disambiguation Notes (`[grammar.notes]`):**
> 1. **`else if` (`E1068`):** A same-line `else if` sequence MUST be rejected with `E1068`. An `else` followed by a newline and `if` parses as a nested `IfStmt` inside `else`, requiring its own `end`.
> 2. **Optional Capture Precedence (`E1046`):** Because `|` is also bitwise OR (`BitOrExpr`), an unparenthesized `cond` immediately preceding `|v| then` MUST bind at least as tightly as `BitOrExpr` (precedence $\ge 5$); lower-precedence expressions such as `??` MUST be parenthesized (`if (a ?? b) |v| then`).
> 3. **Field Punning:** In `FieldInit`, omitting `= Expr` (`Pt{ x, y }`) desugars to `Pt{ x = x, y = y }`.
> 4. **Left-Associative `??`:** `??` shares lowest binary precedence (`1`) with `or`/`||` and is **left-associative** (`a ?? b ?? c` parses as `(a ?? b) ?? c`).

### 1.4 Normative Static Diagnostics & Rejection Rules `[static.reject]`

1. **Out-of-Core Rejection (`E3900`):** Constructs parsed by `lunaria-syntax` outside `[CORE]` MUST fail static checking with `E3900`:
   - Primitive names `u8`, `i32`, `u32`, `u64`, `f32`, `RID`;
   - Type forms `[]T`, `!T`, `weak ?T`, `fn(...)`;
   - Declarations `import`, `enum`, `.Variant` shorthand, `interface`, `@arena` or non-`@host` capabilities;
   - Control/expressions: `for` loops, `match`, valued `break expr`, `if` in value position, closures `|...|`, `inline`, method receivers, trailing blocks, named call arguments `f(a = 1)`, parameter/field defaults, ranges (`..`, `..=`), array slicing, format strings `f"..."`, and reserved non-core builtins `arena_alloc(...)`, `weak(...)`, `err(...)`.
2. **Core Static Diagnostic Catalog:**
   - `E0001`–`E0008`: Lexical errors (`[grammar.lex]`).
   - `E1001`–`E1068`: Syntactic errors (`E1063` when parser recursion depth exceeds `512`).
   - `E3001`: Unknown type identifier.
   - `E3002`: Type mismatch in variable/const initialization, assignment, condition (`bool` required), or call argument count/types.
   - `E3003`: `return` value mismatch with enclosing function return type, or missing return expression for non-`unit` return.
   - `E3005`: Reassignment to `let`, parameter, or `const`; field mutation on an immutable local value `struct` or temporary value `struct` rvalue.
   - `E3007`: Unknown field name in struct literal `S{ bad = ... }`.
   - `E3010`: Missing `const` initializer, or checker expression depth exceeding `512`.
   - `E3011`: Unresolved value/function/const identifier (note: module-level `const` declarations resolve sequentially top-to-bottom without forward `const` references).
   - `E3012`: Access to nonexistent field on `struct` or `ref struct`.
   - `E3013`: Incompatible operand types for unary, binary, or compound-assignment operators.
   - `E3014`: Non-`i64` bound passed to `str.slice(lo, hi)`.
   - `E3016`: Duplicate field name in `struct`, duplicate parameter name, or duplicate function declaration in module.
   - `E3017`: `break` or `continue` outside a `while` loop.
   - `E3018`: Non-`unit` function fails definite-return analysis along at least one path.
   - `E3105`: **Acyclic Value Struct Rule** — a value `struct` MUST NOT contain itself directly or transitively through value `struct` or `?Struct` fields (`ref struct`, `[..]T`, and `[K]V` indirections break layout cycles).
   - `E4001`: Implementation lowering/codegen resource limit exceeded (`> 255` virtual registers in a function, `> 255` flattened word slots in a struct, `> 256` functions in a module, or `> 65534` constant-pool mask entries).

---

## 2. Semantic Domains & Type Operations `[types]`

### 2.1 Abstract Runtime State & Value Universe `[types.domain]`

Execution operates over $\Sigma = (\text{Scopes}, \text{Globals}, \text{Heap})$, where:
- $\text{Scopes}$ is a stack of lexical frames mapping `Ident -> Val`.
- $\text{Globals}$ maps module-level `const` names to constant values.
- $\text{Heap}$ maps monotonically allocated addresses $h \in \mathbb{N}$ to mutable `HeapObj` records:
  - `StructObj { fields: List<Val> }`
  - `ArrayObj { elems: List<Val> }`
  - `MapObj { val_type: Type, entries: List<(MapKey, Val)> }` where `MapKey ∈ { Bool(bool), I64(i64), Str(bytes) }`.

Runtime values `Val`:
`Unit`, `Bool(b)`, `I64(n)`, `F64(x)`, `Str(bytes)`, `Struct(TypeDefId, List<Val>)`, `RefStruct(None | Some(h))`, `Opt(None | Some(Val))`, `Array(h)`, `Map(h)`, and untyped literal sentinel `Nil`.

### 2.2 Abstract Operation: `DefaultValue(T, Heap)` `[op.default_value]`

1. Match `T`:
   - `unit` $\rightarrow$ `Unit`; `bool` $\rightarrow$ `Bool(false)`; `i64` $\rightarrow$ `I64(0)`; `f64` $\rightarrow$ `F64(+0.0)`; `str` $\rightarrow$ `Str([])`; `?U` $\rightarrow$ `Opt(None)`; `ref struct S` $\rightarrow$ `RefStruct(None)`.
   - `[..]U`: Allocate fresh $h$ in `Heap` with `ArrayObj { elems: [] }`; return `Array(h)`.
   - `[K]V`: Allocate fresh $h$ in `Heap` with `MapObj { val_type: V, entries: [] }`; return `Map(h)`.
   - `struct S` with declared fields $(f_1: T_1, \dots, f_k: T_k)$: evaluate `! DefaultValue(T_i, Heap)` in declaration order $i = 1 \dots k$ and return `Struct(S, vals)`.

### 2.3 Abstract Operation: `Coerce(val, srcType, targetType, Heap)` `[op.coerce]`

1. If `targetType` is `?U`:
   1. If `val` is `Nil`, return `Opt(None)`.
   2. If `srcType == ?U` and `val` is `Opt(_)`, return `val`.
   3. Return `Opt(Some(! Coerce(val, srcType, U, Heap)))`.
2. If `targetType` is `ref struct S`:
   1. Return `RefStruct(None)` if `val` is `Nil`, else `val`.
3. If `val` is `Nil`: return `! DefaultValue(targetType, Heap)`.
4. Return `val`.

### 2.4 Abstract Operation: `ValuesEqual(lhs, rhs)` `[op.equal]`

1. `(Bool(a), Bool(b))` $\rightarrow$ `a == b`; `(I64(a), I64(b))` $\rightarrow$ `a == b`.
2. `(F64(a), F64(b))` $\rightarrow$ `false` if either is `NaN`; `true` if `-0.0` and `+0.0`; else IEEE 754 numeric equality.
3. `(Str(a), Str(b))` $\rightarrow$ exact byte-sequence equality.
4. `(Struct(S, f1), Struct(S, f2))` $\rightarrow$ `true` iff `! ValuesEqual(f1[i], f2[i])` holds for all $i$. *(See `[errata.lbc_v3]` E-3 for current LBC v3 multi-slot limitation.)*
5. `(RefStruct(a), RefStruct(b))` $\rightarrow$ `a == b` (handle identity); `(RefStruct(a), Nil)` / `(Nil, RefStruct(a))` $\rightarrow$ `a == None`.
6. `(Opt(a), Nil)` / `(Nil, Opt(a))` $\rightarrow$ `a == None`; `(Opt(None), Opt(None))` $\rightarrow$ `true`; `(Opt(Some(a)), Opt(Some(b)))` $\rightarrow$ `! ValuesEqual(a, b)`; `(Opt(Some(a)), v)` / `(v, Opt(Some(a)))` (for non-nil `v`) $\rightarrow$ `! ValuesEqual(a, v)`; `(Opt(None), _)` / `(_, Opt(None))` $\rightarrow$ `false`. *(See `[errata.lbc_v3]` E-3.)*
7. `(Array(h1), Array(h2))` $\rightarrow$ `h1 == h2`; `(Map(h1), Map(h2))` $\rightarrow$ `h1 == h2` (handle identity).

---

## 3. Place Resolution & Mutation Semantics `[eval.place]`

An assignable target (`Place`) consists of `root ∈ { Var(frame_idx, name), HeapField(h, field_idx), HeapIndex(h, idx), MapEntry(h, key) }` and trailing value-struct `field_path: List<usize>`.

### 3.1 Normative Evaluation Order for Assignment (`target op= rhs`) `[eval.stmt.assign]`

1. Evaluate `target`'s base container and any index subexpressions `[idxExpr]` left-to-right once:
   - Intermediate dereferences `(r.a).b = rhs` where an intermediate `r` or `r.a` is `RefStruct(None)` trap immediately with **`Trap(TrapOob)`** before `rhs` is evaluated.
   - Intermediate array reads `(a[i]).x = rhs` where `i < 0` or `i >= len` trap immediately with **`Trap(TrapOob)`** before `rhs` is evaluated.
2. For outermost direct stores (`a[i] = rhs`, `r.f = rhs`) vs. compound assignments (`target += rhs`):
   - Normatively, `ResolvePlace` validates `0 <= i < len` and `r != nil` prior to evaluating `rhs` (`Trap(TrapOob)` on violation), then evaluates `rhs`, computes `ApplyBinary` if compound, and writes the target. *(See `[errata.lbc_v3]` E-1 for current compiler store-time validation ordering.)*

---

## 4. Statement Evaluation Algorithms `[eval.stmt]`

1. **`ExecuteBlock(stmts)` `[eval.stmt.block]`:** Push empty frame onto `Scopes`; execute `stmts` sequentially until an abrupt completion (`!= Normal(empty)`) or block end; pop frame; return completion.
2. **`VarDecl` (`let` / `var` / local `const`) `[eval.stmt.var]`:** If `init` is present, `raw = ? Evaluate(init)` and `val = ! Coerce(raw, StaticType(init), T, Heap)`; else `val = ! DefaultValue(T, Heap)`. Bind in top frame; return `Normal(empty)`.
3. **`IfStmt` `[eval.stmt.if]`:**
   - Optional capture `if condExpr |v| then thenBlock ...`: let `cVal = ? Evaluate(condExpr)`. If `cVal` is `Opt(Some(payload))`, execute `thenBlock` in a fresh scope binding immutable `v -> payload`; otherwise proceed to `elif` / `else`. *(See `[errata.lbc_v3]` E-5 regarding `RefStruct` capture.)*
   - Boolean branch `if condExpr then thenBlock ...`: let `Bool(b) = ? Evaluate(condExpr)`; if `b` is `true`, execute `thenBlock`, else test subsequent `elif` / `else`.
4. **`WhileStmt`, `Break`, `Continue`, `Return` `[eval.stmt.loop]`:**
   - `while cond do body end`: loop evaluating `Bool(b) = ? Evaluate(cond)`; exit `Normal(empty)` on `false`; execute `body` (absorbing `Continue`, exiting `Normal(empty)` on `Break`, propagating `Return`/`Trap`).
   - `return expr?`: return `Return(Unit)` if omitted, else `Return(! Coerce(? Evaluate(expr), StaticType(expr), RetType, Heap))`.

---

## 5. Expression Evaluation Algorithms `[eval.expr]`

1. **Short-Circuit Operators `[eval.binary.short]`:**
   - `lhs and rhs` (`&&`): `Bool(l) = ? Evaluate(lhs)`; if `!l`, return `Normal(Bool(false))` without evaluating `rhs`; else `Evaluate(rhs)`.
   - `lhs or rhs` (`||`): `Bool(l) = ? Evaluate(lhs)`; if `l`, return `Normal(Bool(true))` without evaluating `rhs`; else `Evaluate(rhs)`.
   - `lhs ?? rhs` `[eval.binary.coalesce]`: for `lhs: ?T` and `rhs` coercible to `T`, let `l = ? Evaluate(lhs)`. If `l` is `Opt(Some(v))`, return `Normal(v)` without evaluating `rhs`; if `Opt(None)`, return `Normal(! Coerce(? Evaluate(rhs), StaticType(rhs), T, Heap))`. *(See `[errata.lbc_v3]` E-5.)*
2. **Eager Binary & Unary Operators `[eval.binary.eager]`:**
   - Evaluate `l = ? Evaluate(lhs)`, then `r = ? Evaluate(rhs)`:
     - `i64` `+`, `-`, `*`, unary `-`: two's-complement modulo-$2^{64}$ wrapping.
     - `i64` `/`, `%`: truncate toward zero; **`Trap(TrapOob)`** if `r == 0`; `(-2^63) / -1 == -2^63`, `(-2^63) % -1 == 0`.
     - `i64` `&`, `|`, `^`, unary `~`: 64-bit bitwise ops; `<<` logical shift and `>>` arithmetic sign-extending shift by `r & 63`.
     - `f64` `+`, `-`, `*`, `/`, unary `-`: IEEE 754 binary64 arithmetic without traps. *(Note: `f64 % f64` is currently unimplemented in LBC v3 emission; see `[errata.lbc_v3]` E-4.)*
     - `str + str`: UTF-8 byte concatenation.
     - `<`, `<=`, `>`, `>=`: signed order on `(i64, i64)`, IEEE 754 unordered-safe comparison on `(f64, f64)` (`false` on `NaN`). *(For `(str, str)`, see `[errata.lbc_v3]` E-3.)*
     - `==`, `!=`: `! ValuesEqual(l, r)`.
3. **Explicit Casts (`expr as T`, `T ∈ { i64, f64, bool }`) `[eval.cast]`:**
   - `bool -> i64`: `0` / `1`; `bool -> f64`: `+0.0` / `1.0`.
   - `f64 -> i64`: `NaN -> 0`; $\ge 2^{63} \rightarrow 2^{63}-1$; $\le -2^{63} \rightarrow -2^{63}$; else truncate toward zero.
   - `i64 -> f64`: IEEE 754 round-to-nearest-even.
   - `i64 -> bool`: `n != 0`; `f64 -> bool`: `not is_nan(x) and x != 0.0`.
4. **Literals `[eval.literals]`:**
   - `S{ f_1 = e_1, ... }`: evaluates supplied field expressions left-to-right in source order (later duplicate fields overwrite earlier ones), fills omitted declared fields via `DefaultValue`, and yields a `Struct` value or fresh heap `RefStruct(Some(h))`.
   - `[e_1, ...]` (`[..]T`): evaluates elements left-to-right, coerces to `T`, returns fresh `Array(h)`.
   - `{ k_1 = v_1, ... }` (`[K]V`): evaluates `k_j` then `v_j` left-to-right, overwriting duplicate keys in place, returns fresh `Map(h)`. *(See `[errata.lbc_v3]` E-2 when `k_1` starts with an `Ident`.)*
5. **Postfix Access, Calls & Builtins `[eval.postfix]`:**
   - `obj.field`: `.len` on `str`/`[..]T`/`[K]V` returns `I64(count)`; field read on `Struct` or `RefStruct(Some(h))` returns field value; field read on `RefStruct(None)` traps with **`Trap(TrapOob)`**.
   - `arr[i]`: requires `0 <= i < len`, else **`Trap(TrapOob)`**.
   - `map[k]`: returns stored value if present, else `! DefaultValue(V, Heap)` without mutating `map`.
   - `f(a_1, ..., a_n)` `[eval.call]`: evaluates arguments left-to-right; traps with **`Trap(TrapOob)`** if call depth reaches `MAX_CALL_DEPTH` (`256`, `SPECIFICATION.md` `[isa.opcodes]`) or register stack overflows, or `Trap(TrapFuel)` on fuel exhaustion.
   - Builtins `[eval.builtin]`:
     - `x.len()` on `str`, `[..]T`, `[K]V` and `len(x)` on `[..]T`, `[K]V` (`str` pending E-6) $\rightarrow$ `I64(count)`.
     - `s.slice(lo, hi)` $\rightarrow$ half-open UTF-8 subrange `[lo, hi)`, trapping **`Trap(TrapOob)`** if `lo < 0`, `hi < 0`, `lo > hi`, `hi > s.len`, or either bound splits a UTF-8 code point.
     - `arr.push(v)` $\rightarrow$ appends coerced `v` to `arr`, returning `Unit`.
     - `map.get(k)` $\rightarrow$ returns `Opt(Some(v))` on hit, `Opt(None)` on miss.

---

## 6. LBC v3 Implementation Conformance Errata `[errata.lbc_v3]`

Autonomous agents modifying `lunaria-syntax`, `lunaria-compiler`, or `oracle_diff` MUST account for the following tracked implementation divergences between the normative clauses above and the current LBC v3 compiler/oracle baseline:

| ID | Clause | Current Compiler / VM vs. Oracle Behavior | Required Resolution |
| :--- | :--- | :--- | :--- |
| **E-1** | `[eval.stmt.assign]` | In `ir/lower/assign.rs`, outermost `a[i] = rhs`, `r.f = rhs`, and compound `a[i] += rhs` evaluate `rhs` *before* emitting `ArrSet`/`RefFieldSet`/`ArrGet` bounds/null checks, whereas `oracle/eval.rs` validates bounds/null inside `resolve_place` *before* `rhs`. | Move `ArrGet`/`ArrFieldGet`/`RefFieldGet` (or upfront check) before `rhs` lowering in `assign.rs`. |
| **E-2** | `[grammar.ebnf]` (`MapLit`) | `parser/expr.rs` (`parse_brace_lit`) branches to untyped `StructLit { ty: None }` whenever `{` is immediately followed by `TokenKind::Ident`, causing map literals with identifier first keys (`{ k = 1 }`) to fail lowering with `E4001` (or `E1040` on `{ k + "a" = 1 }`). | Disambiguate `{` literals cleanly (or parenthesize identifier map keys `{(k) = 1}` until v2 `[k: v]` syntax lands). |
| **E-3** | `[op.equal]`, `[eval.binary.eager]` | `ir/expand.rs` (`SemOp::Cmp`) compares only `slot[0]`! Consequently, multi-slot `Struct == Struct` compares only field 0, `?T == ?T` compares only the `0`/`1` tag (`Some(1) == Some(2)` wrongly yields `true`), and `str < str` compares heap pointers instead of UTF-8 bytes. | Expand multi-slot structural `==`/`!=` and `LunaStr` byte ordering in `ir/lower` / `expand`, or reject with `E3013`. |
| **E-4** | `[eval.binary.eager]` & `[static.reject]` | `TypeChecker` accepts `f64 % f64` (no `OP_REM_F64` in `emit.rs` $\rightarrow$ `E4001`) and omits upfront `E3002`/`E3013` operand checks on unary ops, `==`/`<`/`and`/`or`, `as` casts, `const` type annotations, and struct/array/map literal elements (deferring rejection to `E4001`). | Tighten `checker/expr.rs` & `decls.rs` type checks and either emit `fmod` for `f64 % f64` or reject with `E3013`. |
| **E-5** | `[eval.stmt.if]`, `[eval.binary.coalesce]` | `ir/lower` requires `Type::Optional(_)` for `if x \|v\|` and `lhs ?? rhs` (rejecting bare `RefStruct` and chained `?T ?? ?T` with `E4001`), and `checker/expr.rs` accepts `?Struct.field` without populating `field_targets` (`E4001`). | Align `TypeChecker` and `ir/lower` on `?T` chaining, `RefStruct` null-unwrapping, and `?Struct.field`. |
| **E-6** | `[eval.builtin]` & `[types.domain]` | (a) `check_builtin_call("len")` omits `Type::Str` (`len("hi")` emits `E3002`, though `s.len` and `s.len()` work); (b) `lower_module_const` re-evaluates module `const` initializers inline at each use site whereas `oracle` evaluates `const`s once at startup; (c) lowering `nil` as `[..]T` outside `VarDecl` emits null `0u64` (causing lazy POD `OP_ARRAY_PUSH` allocation without `pass_sem_arc` drop tracking). | Add `Type::Str` to `len()`, restrict `const` to pure scalar/string expressions, and lower `nil` of `[..]T`/`[K]V` via `emit_default_val`. |
