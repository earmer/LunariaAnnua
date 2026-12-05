//! End-to-end execution tests for operators, casts, structs, arrays, slices, maps, and strings.

mod common;

use common::{execute_source, run_source};
use lunaria_vm::VmStatus;

#[test]
fn integer_remainder_and_bitwise_ops() {
    for (expr, expected) in [
        ("17 % 5", 2),
        ("-17 % 5", -2),
        ("17 % -5", 2),
        ("(1 << 63) % -1", 0),
        ("(1 << 63) / -1", i64::MIN),
        ("0 % 5", 0),
        ("12 & 10", 8),
        ("12 | 10", 14),
        ("12 ^ 10", 6),
        ("~12", -13),
        ("-1 << 2", -4),
        ("-9 >> 2", -3),
        ("1 << 63", i64::MIN),
        ("5 << 64", 5),
        ("-9 >> 0", -9),
        ("1 << -1", i64::MIN),
    ] {
        let src = format!("pub fn main() -> i64\n return {expr}\nend");
        assert_eq!(run_source(&src) as i64, expected, "{expr}");
    }
    let src = "pub fn main() -> i64\n var x = 17\n x %= 5\n return x\nend";
    assert_eq!(run_source(src), 2);
}

#[test]
fn integer_div_and_rem_by_zero_traps_oob() {
    for op in ["/", "%"] {
        let signed = format!("pub fn main() -> i64\n return -7 {op} 0\nend");
        execute_source(&signed, VmStatus::TrapOob);
        let unsigned =
            format!("pub fn main() -> u64\n let x: u64 = 1 << 63\n return x {op} 0\nend");
        execute_source(&unsigned, VmStatus::TrapOob);
    }
}

#[test]
fn unsigned_integer_shifts_div_rem_and_comparisons() {
    let src = r#"
pub fn main() -> i64
    let high: u64 = 1 << 63
    var shifted = high >> 63
    shifted += high % 3
    shifted += high / high
    if high > 0 and high >= 1 and 0 < high and 1 <= high then
        return shifted
    end
    return -1
end
"#;
    assert_eq!(run_source(src), 4);
}

#[test]
fn loops_break_continue_and_recursion() {
    let loop_src = r#"
pub fn main() -> i64
    var sum: i64 = 0
    for i in 1..=10 do
        sum = sum + i
    end
    var k: i64 = 0
    while k < 5 do
        sum = sum + 2
        k = k + 1
    end
    return sum
end
"#;
    assert_eq!(run_source(loop_src), 65);

    let fact_src = r#"
fn fact(n: i64) -> i64
    if n <= 1 then
        return 1
    end
    return n * fact(n - 1)
end
pub fn main() -> i64
    return fact(6)
end
"#;
    assert_eq!(run_source(fact_src), 720);

    let ctrl_src = r#"
fn total(limit: i64) -> i64
    var i = 0
    var sum = 0
    while i < limit do
        i = i + 1
        if i == 2 then
            continue
        end
        if i == 4 then
            break
        end
        sum = sum + i
    end
    return sum
end
pub fn main() -> i64
    var j = 199999
    while j < 200000 do
        j = j + 1
    end
    return total(0) + total(10) + j
end
"#;
    assert_eq!(run_source(ctrl_src), 200004);
}

#[test]
fn i64_wrapping_arithmetic() {
    let wrap_src = r#"
pub fn main() -> i64
    var x = 9223372036854775807
    x = x - 128
    x = x + 128
    return x + 1
end
"#;
    assert_eq!(run_source(wrap_src), i64::MIN as u64);
}

#[test]
fn struct_defaults_methods_and_enum_match() {
    let defaults_src = r#"
struct Pair
    x: i64
    y: i64
end
pub fn main() -> i64
    var pair = Pair{ x = 5, y = 7 }
    pair = Pair{ x = pair.y + 1 }
    let a = pair.x + pair.y
    pair = Pair{ x = 6, y = 8 }
    pair = Pair{ x = 2 }
    return a * 10 + pair.x + pair.y
end
"#;
    assert_eq!(run_source(defaults_src), 82);

    let method_enum_src = r#"
struct Vec2
    x: i64
    y: i64
end
fn (v: Vec2) dot(other: Vec2) -> i64
    return v.x * other.x + v.y * other.y
end
enum Mode
    Fast
    Slow
end
fn weight(m: Mode) -> i64
    match m
        case .Fast => return 10
        case .Slow => return 2
    end
    return 0
end
pub fn main() -> i64
    let a = Vec2{ x = 3, y = 4 }
    let b = Vec2{ x = 2, y = 5 }
    return a.dot(b) + weight(.Fast)
end
"#;
    assert_eq!(run_source(method_enum_src), 36);
}

#[test]
fn numeric_casts_and_nan_to_i64() {
    let cast_src = r#"
pub fn main() -> i64
    let a: i64 = 42
    let f: f64 = a as f64
    let b: i64 = (f + 0.9) as i64
    let m: u8 = (257 as u8)
    let s: i32 = (4294967295 as i32)
    let ok: bool = (5 as bool)
    let flag: i64 = ok as i64
    return b + (m as i64) + (s as i64) + flag
end
"#;
    assert_eq!(run_source(cast_src), 43);

    assert_eq!(
        run_source(
            "pub fn main() -> i64\n let z = 0.0\n let nan = z / z\n return nan as i64\nend\n",
        ),
        0
    );
}

#[test]
fn const_shadowing_in_inner_block() {
    let shadow_src = r#"
const X: i64 = 100
pub fn main() -> i64
    var res: i64 = X
    if true then
        var X: i64 = 0
        X = 7
        res += X
    end
    return res
end
"#;
    assert_eq!(run_source(shadow_src), 107);
}

#[test]
fn struct_field_assignment_and_aliases() {
    let src = r#"
struct Pair
    x: i64
    y: i64
end
struct Value
    p: Pair
    tag: i64
end
ref struct Boxed
    p: Pair
    value: i64
end
fn update(b: Boxed)
    b.p.x += 5
    b.value %= 4
end
pub fn main() -> i64
    var a = Value{ p = Pair{ x = 1, y = 2 }, tag = 3 }
    let copy = a
    a.p.y = 4
    a.tag += 2
    let b = Boxed{ p = a.p, value = 11 }
    let alias = b
    update(alias)
    return copy.p.y * 10000 + a.p.y * 1000 + a.tag * 100 + b.p.x * 10 + b.value
end
"#;
    assert_eq!(run_source(src), 24563);
}

#[test]
fn in_place_quicksort() {
    let src = r#"
fn quicksort(a: [..]i64, lo: i64, hi: i64)
    if lo >= hi then
        return
    end
    let pivot = a[hi]
    var next = lo
    for i in lo..hi do
        if a[i] >= pivot then
            continue
        end
        let old = a[next]
        a[next] = a[i]
        a[i] = old
        next += 1
    end
    a[hi] = a[next]
    a[next] = pivot
    quicksort(a, lo, next - 1)
    quicksort(a, next + 1, hi)
end

pub fn main() -> i64
    let a = [4, -2, 7, 4, 0, -8, 1]
    quicksort(a, 0, len(a) - 1)
    var signature = 0
    for i, x in a do
        signature = signature * 10 + (x + 8) + i
    end
    return signature
end
"#;
    let expected = [-8, -2, 0, 1, 4, 4, 7]
        .into_iter()
        .enumerate()
        .fold(0, |acc, (i, x)| acc * 10 + (x + 8) as u64 + i as u64);
    assert_eq!(run_source(src), expected);
}

#[test]
fn struct_array_and_slice_aliasing() {
    let src = r#"
struct Priority
    rank: i64
    id: i64
end

fn window(a: [..]Priority) -> []Priority
    return a[1..=2]
end

pub fn main() -> i64
    var a: [..]Priority = [
        Priority{ rank = 5, id = 1 },
        Priority{ rank = 1, id = 2 },
        Priority{ rank = 3, id = 3 },
    ]
    let view = window(a)
    let last = view[1]
    view[1] = view[0]
    view[0] = last
    for k in 0..20 do
        a.push(Priority{ rank = k, id = 9 })
    end
    view[..][0].rank += 5
    view[1].id = 7
    var result = 0
    for i, entry in view do
        result = result * 100 + entry.rank * 10 + entry.id + i
    end
    if a.len() == 23 and view.len == 2 and a[1].rank == 8 and a[2].id == 7 then
        return result
    end
    return -1
end
"#;
    assert_eq!(run_source(src), 8318);
}

#[test]
fn array_scalar_element_types_and_empty_arrays() {
    let src = r#"
pub fn main() -> i64
    var floats: [..]f64
    let alias = floats
    alias.push(-2.0)
    floats[0] += 0.5
    let flags: []bool = [false, true]
    flags[0] = true
    let empty: [..]i64 = []
    if floats[0] < -1.0 and flags[0] and flags[1] and empty[..].len == 0 then
        return 1
    end
    return 0
end
"#;
    assert_eq!(run_source(src), 1);
}

#[test]
fn collection_bounds_runtime_traps_oob() {
    for statement in [
        "let _ = a[-1]",
        "let _ = a[2]",
        "a[2] = 42",
        "a[2] += 42",
        "let _ = a[0..3]",
        "let _ = a[0..=2]",
        "let _ = a[1..0]",
        "let _ = a[-1..1]",
        "let _ = a[1..2][1]",
        "let _ = a[1..1][0]",
    ] {
        let src = format!("pub fn main() -> i64\n var a = [4, 7]\n {statement}\n return 0\nend");
        execute_source(&src, VmStatus::TrapOob);
    }
}

#[test]
fn order_pipeline_maps_and_optionals() {
    let src = r#"
ref struct Order
    id: i64
    amount: i64
    settled: bool
end
fn settle(order: Order, surcharge: i64)
    order.amount += surcharge
    order.settled = true
end
pub fn main() -> i64
    let orders = [Order{ id = 1, amount = 100 }, Order{ id = 2, amount = 250 }]
    let by_name = { "first order with a heap string key" = orders[0] }
    by_name["second"] = orders[1]
    settle(by_name["first order with a heap string key"], 15)
    settle(by_name["second"], 5)
    var total = 0
    for _, order in by_name do
        if order.settled then
            total += order.amount
        end
    end
    if by_name.get("missing") |order| then
        return order.id
    end
    if len(by_name) != 2 or by_name.len != 2 or by_name.len() != 2 then
        return -1
    end
    return total
end
"#;
    assert_eq!(run_source(src), 370);
}

#[test]
fn push_initializes_collection_places() {
    let src = r#"
struct Holder
    values: [..]i64
end
ref struct Store
    holders: [..]Holder
    lookup: [str]i64
end
pub fn main() -> i64
    let s = Store{ holders = [Holder{}] }
    s.holders[0].values.push(7)
    let alias = s.holders[0].values
    alias.push(8)
    s.lookup["total"] = s.holders[0].values[0] + alias[1]
    var more: [..]i64 = nil
    more.push(3)
    return s.lookup["total"] + more[0]
end
"#;
    assert_eq!(run_source(src), 18);
}

#[test]
fn value_struct_binary_heap() {
    let src = r#"
struct Entry
    priority: i64
    id: i64
end

fn push(h: [..]Entry, entry: Entry)
    h.push(entry)
    var child = h.len - 1
    while child > 0 do
        let parent = (child - 1) >> 1
        if h[parent].priority <= h[child].priority then
            break
        end
        let saved = h[parent]
        h[parent] = h[child]
        h[child] = saved
        child = parent
    end
end

pub fn main() -> i64
    var h: [..]Entry = []
    push(h, Entry{ priority = 4, id = 1 })
    push(h, Entry{ priority = 1, id = 2 })
    push(h, Entry{ priority = 3, id = 3 })
    h[0].priority += 1
    var result = 0
    for entry in h do
        result = result * 100 + entry.priority * 10 + entry.id
    end
    return result
end
"#;
    assert_eq!(run_source(src), 224133);
}

#[test]
fn str_len_concat_and_slice() {
    let src = r#"
pub fn main() -> i64
    let a = "hello"
    let b = ", lunaria world!"
    let c = a + b
    if c.len() != 21 then return 1 end
    if c.len != 21 then return 2 end
    if c != "hello, lunaria world!" then return 3 end
    let sub = c.slice(7, 14)
    if sub != "lunaria" then return 4 end
    if sub.len() != 7 then return 5 end

    let plain = "{a} + {b}"
    if plain != "{a} + {b}" then return 6 end

    return 42
end
"#;
    assert_eq!(run_source(src), 42);
}

#[test]
fn enum_variant_path_standalone_and_in_value_and_ref_structs() {
    let src = r#"
enum Color
    Red
    Green
    Blue
end

struct ValHolder
    c: Color
    x: i64
end

ref struct RefHolder
    c: Color
    x: i64
end

pub fn main() -> i64
    let standalone: Color = Color.Blue
    let vh = ValHolder { c = Color.Green, x = 10 }
    let rh = RefHolder { c = Color.Red, x = 20 }
    var sum = 0
    if standalone == Color.Blue then sum += 100 end
    if vh.c == Color.Green then sum += vh.x end
    if rh.c == Color.Red then sum += rh.x end
    return sum
end
"#;
    assert_eq!(run_source(src), 130);
}

#[test]
fn short_circuit_and_or_with_str_ops_and_reused_cmp() {
    let src = r#"
fn count_leading_a(s: str) -> i64
    var i = 0
    let n = s.len()
    while i < n and s.slice(i, i + 1) == "a" do
        i += 1
    end
    return i
end

fn non_zero_or_non_empty(k: i64, t: str) -> i64
    if k != 0 or t != "" then
        return 1
    end
    return 0
end

fn reused_cmp(a: i64, b: i64) -> bool
    let c = a < b
    if c then
        return c
    end
    return false
end

pub fn main() -> i64
    var score = 0
    if count_leading_a("aaab") == 3 then score += 1 end
    if count_leading_a("aaa") == 3 then score += 2 end
    if count_leading_a("") == 0 then score += 4 end
    if non_zero_or_non_empty(5, "") == 1 then score += 8 end
    if non_zero_or_non_empty(0, "hi") == 1 then score += 16 end
    if non_zero_or_non_empty(0, "") == 0 then score += 32 end
    if reused_cmp(2, 5) then score += 64 end
    if not reused_cmp(5, 2) then score += 128 end
    return score
end
"#;
    assert_eq!(run_source(src), 255);
}

#[test]
fn optional_returns_params_if_capture_and_coalesce() {
    let src = r#"
ref struct Boxed
    val: i64
end

ref struct Counter
    hits: i64
end

fn maybe_i64(flag: bool) -> ?i64
    if flag then
        return 42
    end
    return nil
end

fn maybe_str(flag: bool) -> ?str
    if flag then
        return "hello_optional_world"
    end
    return nil
end

fn maybe_box(flag: bool) -> ?Boxed
    if flag then
        return Boxed { val = 77 }
    end
    return nil
end

fn unpack_i64_param(x: ?i64) -> i64
    if x |v| then
        return v
    end
    return -1
end

fn unpack_str_param(s: ?str) -> i64
    if s |v| then
        return v.len()
    end
    return -1
end

fn unpack_box_param(b: ?Boxed) -> i64
    if b |v| then
        return v.val
    end
    return -1
end

fn fallback_i64(c: Counter, v: i64) -> i64
    c.hits += 1
    return v
end

fn fallback_str(c: Counter, s: str) -> str
    c.hits += 1
    return s
end

fn fallback_box(c: Counter, v: i64) -> Boxed
    c.hits += 1
    return Boxed { val = v }
end

pub fn main() -> i64
    var score = 0
    if maybe_i64(true) |v| then
        if v == 42 then score += 1 end
    end
    if maybe_i64(false) |v| then
        score += 1000
    else
        score += 2
    end
    if maybe_str(true) |s| then
        if s == "hello_optional_world" then score += 4 end
    end
    if maybe_str(false) |s| then
        score += 1000
    else
        score += 8
    end
    if maybe_box(true) |b| then
        if b.val == 77 then score += 16 end
    end
    if maybe_box(false) |b| then
        score += 1000
    else
        score += 32
    end

    if unpack_i64_param(9) == 9 and unpack_i64_param(nil) == -1 then score += 64 end
    if unpack_str_param("abc") == 3 and unpack_str_param(nil) == -1 then score += 128 end
    if unpack_box_param(Boxed { val = 55 }) == 55 and unpack_box_param(nil) == -1 then score += 256 end

    let c = Counter { hits = 0 }
    let a = maybe_i64(true) ?? fallback_i64(c, 99)
    let b = maybe_i64(false) ?? fallback_i64(c, 99)
    let s1 = maybe_str(true) ?? fallback_str(c, "fallback")
    let s2 = maybe_str(false) ?? fallback_str(c, "fallback")
    let bx1 = maybe_box(true) ?? fallback_box(c, 88)
    let bx2 = maybe_box(false) ?? fallback_box(c, 88)
    if a == 42 and b == 99 and s1 == "hello_optional_world" and s2 == "fallback" and bx1.val == 77 and bx2.val == 88 and c.hits == 3 then
        score += 512
    end
    return score
end
"#;
    assert_eq!(run_source(src), 1023);
}

#[test]
fn multi_slot_vars_in_loops_with_break_and_continue() {
    let src = r#"
struct Pair
    a: i64
    b: i64
end

pub fn main() -> i64
    var i = 0
    var acc = ""
    var p = Pair { a = 0, b = 0 }
    while i < 10 do
        i += 1
        if i == 2 then
            acc = acc + "x"
            p = Pair { a = p.a + 1, b = p.b }
            continue
        end
        if i == 5 then
            acc = acc + "!"
            p = Pair { a = p.a, b = p.b + 10 }
            break
        end
        acc = acc + "a"
        p = Pair { a = p.a + i, b = p.b + 1 }
    end
    if acc != "axaa!" then return 1 end
    if p.a != 9 then return 2 end
    if p.b != 13 then return 3 end
    return 42
end
"#;
    assert_eq!(run_source(src), 42);
}

#[test]
fn str_slice_passed_directly_to_leaf_and_non_leaf_functions() {
    let src = r#"
fn leaf_len(s: str) -> i64
    return s.len()
end

fn non_leaf_check(s: str) -> i64
    var sum = 0
    var i = 0
    while i < s.len() do
        if s.slice(i, i + 1) == "a" then
            sum += 1
        end
        i += 1
    end
    return sum
end

pub fn main() -> i64
    let s = "abacad"
    let a = leaf_len(s.slice(1, 5))
    let b = non_leaf_check(s.slice(0, 5))
    return a * 10 + b
end
"#;
    assert_eq!(run_source(src), 43);
}

#[test]
fn match_inside_loops_mutates_scalar_and_multi_slot_vars() {
    let src = r#"
enum Kind
    A
    B
    C
end

struct Acc
    x: i64
    y: i64
end

pub fn main() -> i64
    let items: [..]Kind = [Kind.A, Kind.C, Kind.B, Kind.A]
    var out = ""
    var sum = 0
    var acc = Acc { x = 0, y = 0 }
    for k in items do
        match k
            case .A =>
                out = out + "a"
                sum += 10
                acc.x += 1
            case .B =>
                out = out + "b"
                acc.y += 2
            case .C =>
                sum += 1
        end
    end
    var i = 0
    while i < 3 do
        match i
            case 0 => out = out + "0"
            case 2 => out = out + "2"
            case _ => sum += 100
        end
        i += 1
    end
    if out != "aba02" then return 1 end
    if sum != 121 then return 2 end
    if acc.x != 2 or acc.y != 2 then return 3 end
    return 0
end
"#;
    assert_eq!(run_source(src), 0);
}

#[test]
fn optional_nil_equality_and_inequality() {
    let src = r#"
ref struct Boxed
    v: i64
end

fn opt_i64(ok: bool) -> ?i64
    if ok then return 7 end
    return nil
end

fn opt_str(ok: bool) -> ?str
    if ok then return "long_heap_optional_string" end
    return nil
end

fn opt_box(ok: bool) -> ?Boxed
    if ok then return Boxed { v = 9 } end
    return nil
end

pub fn main() -> i64
    var score = 0
    if opt_i64(false) == nil and nil == opt_i64(false) then score += 1 end
    if opt_i64(true) != nil and nil != opt_i64(true) then score += 2 end
    if opt_str(false) == nil and nil == opt_str(false) then score += 4 end
    if opt_str(true) != nil and nil != opt_str(true) then score += 8 end
    if opt_box(false) == nil and nil == opt_box(false) then score += 16 end
    if opt_box(true) != nil and nil != opt_box(true) then score += 32 end
    if not (opt_i64(true) == nil) and not (opt_str(false) != nil) and not (opt_box(true) == nil) then
        score += 64
    end
    return score
end
"#;
    assert_eq!(run_source(src), 127);
}

#[test]
fn register_pressure_245_to_260_exact_within_bounds_and_clean_error_on_overflow() {
    // 245 live scalars + StrConcat (needs 6 temp slots -> 251 <= 255) must compile and run accurately.
    let mut ok_src = String::from("pub fn main() -> i64\n");
    for i in 0..240 {
        ok_src.push_str(&format!("    let v{i}: i64 = 1\n"));
    }
    ok_src.push_str("    let s = \"hello_world_\" + \"lunaria_245\"\n");
    ok_src.push_str("    var sum: i64 = s.len()\n");
    for i in 0..240 {
        ok_src.push_str(&format!("    sum += v{i}\n"));
    }
    ok_src.push_str("    return sum\nend\n");
    assert_eq!(run_source(&ok_src), 240 + 23);

    // 256 live values + ArrayPush must return a clean CompileError (register overflow) rather than silently wrapping.
    let mut ovf_src = String::from("pub fn main() -> i64\n    var arr: [..]i64 = []\n");
    for i in 0..256 {
        ovf_src.push_str(&format!("    let v{i}: i64 = -({i} + 1)\n"));
    }
    ovf_src.push_str("    arr.push(v0)\n    var sum: i64 = 0\n");
    for i in 0..256 {
        ovf_src.push_str(&format!("    sum += v{i}\n"));
    }
    ovf_src.push_str("    return sum + arr[0]\nend\n");
    assert!(
        lunaria_compiler::compile_source("reg_overflow_256", &ovf_src).is_err(),
        "exceeding 255 registers must return a clean CompileError"
    );
}

#[test]
fn nested_loop_coalescing_preserves_shared_registers() {
    let src = r#"
pub fn main() -> i64
    var outer_sum: i64 = 0
    var i: i64 = 0
    while i < 5 do
        var j: i64 = 0
        var inner_acc: i64 = i * 10
        while j < 4 do
            let tmp = inner_acc + j
            inner_acc = tmp + 1
            j += 1
        end
        outer_sum += inner_acc + i
        i += 1
    end
    return outer_sum
end
"#;
    // For i in 0..5: inner_acc starts at 10*i, each of 4 iters adds j+1 -> +10 -> 10*i + 10.
    // outer_sum += (10*i + 10) + i = 11*i + 10. Sum_{i=0..4} (11*i + 10) = 11*10 + 50 = 160.
    assert_eq!(run_source(src), 160);
}

#[test]
fn phase3_variable_shadowing_across_scopes() {
    let src = r#"
pub fn main() -> i64
    var total: i64 = 0
    let x: i64 = 100
    if true then
        let x: str = "hello"
        total += x.len
    end
    total += x

    let y: i64 = 7
    let opt: ?i64 = 20
    if opt |y| then
        total += y
    end
    total += y

    var i: i64 = 50
    for i in 0..4 do
        total += i
    end
    total += i

    var w: i64 = 0
    while w < 2 do
        let i: str = "ab"
        total += i.len
        w += 1
    end
    total += i
    return total
end
"#;
    // 5 + 100 + 20 + 7 + (0+1+2+3) + 50 + (2+2) + 50 = 242
    assert_eq!(run_source(src), 242);
}

#[test]
fn phase3_recursive_function_runs_cleanly() {
    let src = r#"
fn fib(n: i64) -> i64
    if n <= 1 then
        return n
    end
    return fib(n - 1) + fib(n - 2)
end
pub fn main() -> i64
    return fib(10)
end
"#;
    assert_eq!(run_source(src), 55);
}

#[test]
fn phase4_lbc_compilation_is_byte_deterministic() {
    let src = r#"
struct Item
    name: str
    score: i64
end
enum Mode
    Fast
    Safe
end
fn process(items: [..]Item, mode: Mode) -> i64
    var m: [str]i64 = nil
    for item in items do
        let prev = m.get(item.name) ?? 0
        m[item.name] = prev + item.score
    end
    var total: i64 = 0
    for k, v in m do
        match mode
            case Mode.Fast => total += v + k.len
            case Mode.Safe => total += v
        end
    end
    return total
end
pub fn main() -> i64
    var items: [..]Item = nil
    items.push(Item{ name = "alpha", score = 10 })
    items.push(Item{ name = "beta", score = 20 })
    items.push(Item{ name = "alpha", score = 5 })
    return process(items, Mode.Fast)
end
"#;
    let baseline =
        lunaria_compiler::compile_source("det_test", src).expect("compile_source").module.encode();
    for _ in 0..9 {
        let bytes = lunaria_compiler::compile_source("det_test", src)
            .expect("compile_source")
            .module
            .encode();
        assert_eq!(bytes, baseline, "compiled .lbc bytecode must be byte-deterministic");
    }
}
