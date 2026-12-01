# Lunaria `[CORE]` — Normative Execution Semantics (frozen)

This document is the sole normative reference for the single-file, stdlib-free `[CORE]`
executable subset. It describes observable results only — no VM, ABI, bytecode, allocation
strategy, or diagnostic details. Each numbered step is deterministic. Where
`SPECIFICATION.md` disagrees with this document, this document wins.

## [scope]

1. `[CORE]` is exactly one `.luna` source file with a `pub fn main() -> i64` entry point.
2. `import`, `std.*`, `@host fn`, and every host-provided symbol are **outside** `[CORE]`.
3. The following syntax is `[NOT-LOWERED]` and therefore **outside** `[CORE]`; an oracle
   must reject it rather than assign it semantics: `!T` (result types), `try`, `catch`,
   `err`, `weak`, closures (`fn` expressions and `|x| ...`), interfaces, enum payload
   constructors (`Enum.Variant(value)`), the `inline` modifier, default parameter values
   (`fn f(a = 1)`), declaration-site field defaults (`x: i64 = 1`), valued `break`,
   `match` guards (`case p if c =>`), and `if`/`match` in expression position.
4. `if` and `match` are statements with type `unit`; using one as a value is outside `[CORE]`.
5. Traps are observable outcomes. The only trap name used here is `TrapOob`.

## [types]

1. The type set of `[CORE]` is: `unit`, `bool`, `i64`, `u64`, `u32`, `f64`, `u8`, `i32`,
   `f32`, `str`, value `struct`, `ref struct`, `@arena struct`, unit `enum`, `?T`, `[]T`,
   `[..]T`, and `[K]V`.
2. `unit` (spelled `unit` or `void`) has no runtime value; it is used only as a return type.
3. `bool` has exactly `true` and `false`.
4. `i64` is a signed 64-bit two's-complement integer; `u64` is unsigned 64-bit.
5. `u32` is a **spelling alias for `u64`**: it is canonicalized to `u64` and does not
   truncate to 32 bits.
6. `i32` and `u8` are narrow integers carried in a 64-bit word. Arithmetic on them is
   performed in the 64-bit signed or unsigned domain selected by the static type; width
   reduction occurs only through an explicit `as` cast (see `[num.cast]`).
7. `f64` is IEEE 754 binary64; `f32` is IEEE 754 binary32 carried in a 64-bit word.
8. `str` is an immutable byte string. `[]T` is a two-part view `{data, len}` over elements
   of `T`. `[..]T` is a growable owned array; `[K]V` is an owned map.
9. A unit `enum` declares named variants only; each variant name denotes a distinct
   integer tag. `Enum.Variant` and the shorthand `.Variant` both denote that tag.
10. `?T` is an optional: tag `0` is `nil`, tag `1` means a payload of `T` is present.
11. Omitted initializers and uninitialized variables take these exact defaults:
    1. `bool`, `i64`, `u64`, `u32`, `i32`, `u8`, `f64`, `f32`, `enum`, `?T`, and any
       reference type other than the six below: every slot is zero; for `bool` that is
       `false`, for `f64`/`f32` that is `+0.0`, for `?T` that is `nil`.
    2. `str`: the empty string.
    3. `[]T`: the empty view `{data = nil, len = 0}`.
    4. `[..]T`: a fresh empty array.
    5. `[K]V`: a fresh empty map.
    6. value `struct`: the defaults of its fields, in declaration order.
    7. `ref struct` and `@arena struct`: a nil handle.

## [prec]

1. Binary operators bind according to the following table. Higher number binds tighter;
   every binary operator is **left-associative** (`a op b op c` is `(a op b) op c`).

   | Level | Operators | Meaning |
   | ---: | --- | --- |
   | 1 | `??` | coalesce |
   | 1 | `or`, `\|\|` | logical or |
   | 2 | `and`, `&&` | logical and |
   | 3 | `..`, `..=` | half-open / inclusive range |
   | 4 | `==`, `!=` | equality / inequality |
   | 5 | `<`, `<=`, `>`, `>=` | ordering |
   | 6 | `\|` | bitwise or |
   | 7 | `^` | bitwise xor |
   | 8 | `&` | bitwise and |
   | 9 | `<<`, `>>` | left / right shift |
   | 10 | `+`, `-` | addition / subtraction |
   | 11 | `*`, `/`, `%` | multiplication / division / remainder |

2. Unary operators bind tighter than every binary operator: `-` (negation), `not` / `!`
   (logical not), `~` (bitwise not). The `!` form is also the (unsupported) type prefix
   for `!T`; in expression position it is logical not.
3. Assignment operators are `=`, `+=`, `-=`, `*=`, `/=`, `%=`; they are right-associative
   and bind looser than level 1.
4. `elif` and `elseif` are spelling-equivalent branch-chain keywords, not operators. A
   same-line `else if` is not a chain form; a newline after `else` introduces a nested
   `if` requiring its own `end`.
5. Parentheses override the table; `{}` is reserved for struct and map literals; `[]` is
   reserved for array/slice literals and indexing.

## [num.arith]

1. Integer `+`, `-`, `*` and unary `-` wrap modulo 2^64 and are interpreted as signed for
   `i64`/`i32` and unsigned for `u64`/`u8`/`bool`. No overflow trap occurs.
2. Integer operands of mixed signedness are not implicitly converted; a mismatch is a
   compile-time error, not a runtime value conversion. Integer and float operands may not
   be mixed without an explicit `as` cast.
3. Shifts use only the low six bits of the right operand: the effective shift count is
   `rhs & 63`, so a count of 64 means 0 and a count of 65 means 1.
4. `>>` is arithmetic (sign-propagating) for signed operands and logical (zero-filling)
   for unsigned operands.
5. Integer `/` and `%` truncate toward zero: the quotient discards the fractional part,
   and the remainder has the sign of the dividend.
6. If the divisor is zero, `/` and `%` produce `TrapOob` for both signed and unsigned
   operands.
7. `i64::MIN / -1` produces `i64::MIN`; `i64::MIN % -1` produces `0`.
8. `f64` `+`, `-`, `*`, `/` follow IEEE 754 binary64 without traps: division by zero
   produces `+Inf`, `-Inf`, or `NaN` per IEEE rules, and any operation with a `NaN`
   operand produces `NaN`.
9. `f64` comparisons are IEEE 754: `NaN` compares false for `<`, `<=`, `>`, `>=`, and
   `==`, and true for `!=`. Signed zeros compare equal.
10. Arithmetic, bitwise, and shift operations take the type of the left operand;
    comparison and logical operations produce `bool`; a range produces `[]i64`.
    No implicit narrowing back to `u8` or `i32` occurs.

## [num.cast]

1. `expr as T` is the only conversion mechanism. There are no implicit numeric
   conversions except the contextual typing of an unsuffixed literal by an explicit
   type annotation.
2. Integer to `f64`: convert the integer value to the nearest representable binary64
   value, ties to even. `f32` to `f64` is exact.
3. `f64` to `i64`: if the value is `NaN`, the result is `0`; if it is greater than or
   equal to 2^63, the result is `i64::MAX`; if it is less than or equal to -2^63, the
   result is `i64::MIN`; otherwise discard the fractional part (truncate toward zero).
4. `f64` to `u64`: if the value is `NaN` or less than or equal to zero, the result is
   `0`; if it is greater than or equal to 2^64, the result is `u64::MAX`; otherwise
   truncate toward zero.
5. `f64` to `f32`: round to the nearest representable binary32 value (IEEE round-to-nearest).
6. Integer to `i32`: take the low 32 bits of the two's-complement representation and
   interpret them as a signed 32-bit value.
7. Integer to `u8`: take the low 8 bits.
8. `f64` to `i32` or `u8`: first apply step 3 or step 4 to obtain a 64-bit integer, then
   apply step 6 or step 7.
9. Integer to `bool`: `0` is `false`, every other value is `true`. `f64` to `bool`:
   `+0.0`, `-0.0`, and `NaN` are `false`; every other value is `true`.
10. `u64` to `i64` and `i64` to `u64` reinterpret the same 64-bit pattern.

## [str.fmt]

1. `str` values are compared and concatenated byte-wise: `==`/`!=` compare bytes, and
   `a + b` appends the bytes of `b` to `a`.
2. `s.len` and `s.len()` both return the number of **bytes** in `s` as `i64`; they do not
   count Unicode code points.
3. `s.slice(lo, hi)` returns the bytes in the half-open byte range `[lo, hi)`. It
   produces `TrapOob` if `lo > hi`, if `hi > s.len`, or if either bound is not a UTF-8
   character boundary. A successful slice is a new string value.
4. An `f"..."` literal emits its literal bytes unchanged, except that `{{` emits one
   `{` and `}}` emits one `}`. Each `{expr}` or `{expr:spec}` emits the formatted value
   of `expr`.
5. `spec` has grammar `[fill]align ['#'] ['0'] width ['.' precision] [radix]`:
    1. `align` is `<`, `>`, or `^`; an optional preceding character is the fill
       character, which must be ASCII (otherwise the fill is a space).
    2. `#` is valid only with a radix on an integer; it emits `0x`, `0X`, `0b`, or `0o`.
    3. `width` is clamped to `0..=255`; `precision` is clamped to `0..=254`.
    4. `radix` is one of `x`, `X`, `b`, `o` and is valid only for integers.
    5. `.N` is valid only for `f64` and means exactly `N` digits after the decimal point.
6. Formatting steps:
    1. Produce the sign/prefix, then the body. For a negative `i64`, a non-decimal radix
       formats the 64-bit unsigned pattern rather than emitting a minus sign.
    2. If the content is shorter than `width`, pad to `width`. Numeric values default to
       right alignment; strings and `bool` default to left alignment.
    3. With `0`, default alignment, and a numeric value, insert zero bytes between the
       prefix and the body.
    4. With `^`, put half of the padding on the left (`pad / 2`) and the remainder on the
       right.
    5. Otherwise emit the pad as fill characters on the side selected by `align`.

## [mem.semantics]

1. A value `struct` is copied slot by slot on `let`, assignment, and argument passing.
   Mutating a copy does not affect the source.
2. `ref struct`, `[..]T`, and `[K]V` are shared handles. Copying the handle makes both
   names refer to the same object; a mutation through either name is visible through the
   other.
3. `[]T` is a `{data, len}` view. Copying a view copies those two parts, not the
   elements; both views refer to the same underlying elements. Slicing an array or
   slice produces a view.
4. `str` is immutable; copying a string produces a value that denotes the same bytes.
5. `arena_alloc(V)` and `arena_alloc(Expr)` copy the value into the frame arena and
   return an arena pointer. Later mutations of the source are not visible through the
   returned pointer, and vice versa.

## [eval.order]

1. For a call, evaluate the receiver first (method calls), then bind arguments: a named
   argument supplies the parameter with that name, a positional argument supplies the
   next unbound parameter. Each argument is evaluated exactly once, in parameter order
   after binding.
2. For every binary operator other than `and`, `or`, and `??`, evaluate the left operand
   fully, then the right operand, then compute the result.
3. `and`, `or`, and `??` are strictly left-to-right and short-circuit:
    1. Evaluate the left operand.
    2. For `and`, if it is `false`, result is `false` and the right operand is **not**
       evaluated; it cannot execute effects or trap.
    3. For `or`, if it is `true`, result is `true` and the right operand is **not**
       evaluated.
    4. For `??`, if the left operand is `nil`, evaluate the right operand and use its
       value; otherwise the left payload is the result and the right operand is **not**
       evaluated.
4. Struct, array, and map literal elements are evaluated left to right in source order;
   the container is created after those evaluations.
5. For simple assignment `target = rhs`, evaluate the right-hand side, then write the
   target. For compound assignment `target op= rhs`, read the target, evaluate the
   right-hand side, apply `op`, then write the target.

## [ctrl]

1. `if cond then ... elif cond then ... else ... end` evaluates conditions top to bottom
   and executes the first branch whose condition is `true`; no other branch executes.
2. `if opt |v| then ... end` evaluates `opt` once. If it is non-nil, `v` is bound to the
   payload inside that branch; if it is nil, the branch does not execute and `v` is not
   in scope elsewhere.
3. `while cond do ... end` evaluates `cond` before each iteration. `break` exits the
   innermost loop and `continue` starts its next iteration.
4. `for i in lo..hi do` evaluates `lo` and `hi` once before the loop; `i` takes the
   values `lo, lo+1, ..., hi-1`. `for i in lo..=hi do` includes `hi`.
5. `for x in coll do` and `for i, x in coll do` capture the collection's length once
   before the loop; `i` is a zero-based index and `x` is the element at that index.
6. `for k, v in map do` visits each entry once, binding its key and value. Iteration
   order is unspecified.
7. `match scrutinee ... end` evaluates the scrutinee once, then tests `case` arms in
   source order and executes the first matching arm. Patterns are limited to an `i64` literal,
   a unit-enum shorthand `.Variant`, and the wildcard `_`. A match is not required to be
   exhaustive; if no arm matches, no arm body executes.
8. Reading an array or slice element at an index outside `0..len` produces `TrapOob`.
   Writing at such an index also produces `TrapOob`.

## [coll]

1. `[..]T`: `.push(v)` appends one element; `.len` and `len(a)` return the element count
   as `i64`; `a[i]` reads element `i`; `a[i] = v` writes element `i`.
2. `[]T`: `a[lo..hi]` and `a[lo..=hi]` produce views over the same elements; bounds
   outside the view produce `TrapOob`.
3. `[K]V`: `m[k] = v` inserts or overwrites the entry for `k`. `m[k]` returns the stored
   value; on a miss it returns the zero value of `V` (see `[types]`) and inserts nothing.
4. `m.get(k)` returns `?V`: tag `1` with the value on a hit, `nil` on a miss. `m.len`
   returns the number of entries as `i64`.

> Note: [KNOWN-DIVERGENCE] Maps with signed and unsigned integer keys (`key_ty.is_int()`)
> use an open-addressed hash table in the native fast path, while general keys use a linear
> scan. Hits return identical results, while `m[k]` on a miss currently returns zero on the
> integer-key hash path (`key_ty.is_int()`) and traps with `TrapOob` on the general-key
> linear path; physical entry order is also implementation-defined, so an oracle must not
> depend on map iteration order.
