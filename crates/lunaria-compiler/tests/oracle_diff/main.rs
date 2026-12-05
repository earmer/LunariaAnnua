mod lunasmith;
mod oracle;

use oracle::{DiffOutcome, OracleOutcome, TrapKind, diff_three_way, run_oracle};

fn assert_three_way(src: &str) {
    match diff_three_way(src) {
        DiffOutcome::AgreeOk {
            ..
        }
        | DiffOutcome::AgreeTrap {
            ..
        } => {}
        DiffOutcome::Unsupported(msg) => panic!("oracle unsupported in [CORE] test: {msg}\n{src}"),
        DiffOutcome::OracleCompileError(msg) => {
            panic!("oracle rejected valid source: {msg}\n{src}")
        }
        DiffOutcome::VmCompileError(error) => {
            panic!("compilation failed: {error}\n{src}")
        }
        DiffOutcome::ArcLeak {
            live_count,
        } => panic!("ARC leak detected (live={live_count}):\n{src}"),
        DiffOutcome::Mismatch {
            oracle,
            vm,
            detail,
        } => panic!("{detail}\n  oracle={oracle:?}\n  vm={vm:?}\n{src}"),
    }
}

// =========================================================================
// 1. All pure-core cases from opt_equivalence.rs
// =========================================================================

#[test]
fn opt_equiv_bce_empty_loop_bitmask() {
    assert_three_way(
        r#"
fn sum_n(arr: [..]i64, n: i64) -> i64
    var i: i64 = 0
    var acc: i64 = 0
    while i < n do
        acc += arr[i & 1023]
        i += 1
    end
    return acc
end
pub fn main() -> i64
    let empty: [..]i64 = []
    return sum_n(empty, 0)
end
"#,
    );
}

#[test]
fn opt_equiv_bce_negative_array_index_traps() {
    assert_three_way(
        "pub fn main() -> i64\n let a = [10, 20, 30]\n let idx = -1\n return a[idx]\nend\n",
    );
}

#[test]
fn opt_equiv_licm_aliased_push_in_loop() {
    assert_three_way(
        r#"
fn push_val(xs: [..]i64, v: i64)
    xs.push(v)
end
pub fn main() -> i64
    let a = [10]
    var i: i64 = 0
    var sum: i64 = 0
    while i < 4 do
        push_val(a, i + 20)
        sum += a[i + 1]
        i += 1
    end
    return sum + a.len()
end
"#,
    );
}

#[test]
fn opt_equiv_sroa_struct_reassignment_in_loop() {
    assert_three_way(
        r#"
struct Vec2
    x: i64
    y: i64
end
pub fn main() -> i64
    var p = Vec2{ x = 1, y = 2 }
    var i: i64 = 0
    while i < 5 do
        p = Vec2{ x = p.x + 2, y = p.y + p.x }
        i += 1
    end
    return p.x * 100 + p.y
end
"#,
    );
}

#[test]
fn opt_equiv_leaf_inlining_and_named_args() {
    assert_three_way(
        r#"
fn sum(a: i64, b: i64) -> i64
    return a + b
end
fn sub(a: i64, b: i64) -> i64
    return a * 10 - b
end
pub fn main() -> i64
    return sum(17, 25) * 100 + sub(b = 3, a = 5)
end
"#,
    );
}

#[test]
fn opt_equiv_short_circuit_nil_ref_field_access() {
    assert_three_way(
        r#"
ref struct Node
    x: i64
end
pub fn main() -> i64
    var r: Node = nil
    var score: i64 = 0
    if r != nil and r.x == 1 then score += 100 end
    if r == nil or r.x == 1 then score += 10 end
    return score
end
"#,
    );
}

#[test]
fn opt_equiv_maps_len_iteration_and_miss() {
    assert_three_way(
        r#"
pub fn main() -> i64
    var hi: [i64]i64 = {}
    if hi.len != 0 or len(hi) != 0 or hi.len() != 0 then return 1 end
    if hi[99] != 0 then return 2 end
    if hi.len != 0 then return 3 end
    if hi.get(99) != nil then return 4 end
    var empty_hi_count = 0
    for _, _ in hi do empty_hi_count += 1 end
    if empty_hi_count != 0 then return 5 end
    hi[10] = 100
    hi[20] = 200
    hi[30] = 300
    hi[20] = 250
    if hi.len != 3 or len(hi) != 3 or hi.len() != 3 then return 6 end
    if hi[10] != 100 or hi[20] != 250 or hi[30] != 300 then return 7 end
    if hi[40] != 0 or hi.len != 3 then return 8 end
    var hi_hit = 0
    if hi.get(20) |v| then hi_hit = v end
    if hi_hit != 250 then return 9 end
    if hi.get(40) != nil then return 10 end
    var hi_k_sum = 0
    var hi_v_sum = 0
    var hi_entries = 0
    for k, v in hi do
        hi_k_sum += k
        hi_v_sum += v
        hi_entries += 1
    end
    if hi_entries != 3 or hi_k_sum != 60 or hi_v_sum != 650 then return 11 end
    var hi_k_only = 0
    var hi_k_count = 0
    for k in hi do
        hi_k_only += k
        hi_k_count += 1
    end
    if hi_k_count != 3 or hi_k_only != 60 then return 12 end

    var sm: [str]i64 = {}
    if sm.len != 0 or len(sm) != 0 or sm.len() != 0 then return 21 end
    if sm["missing"] != 0 then return 22 end
    if sm.len != 0 then return 23 end
    if sm.get("missing") != nil then return 24 end
    sm["alpha"] = 10
    sm["beta"] = 20
    sm["gamma_heap_allocated_key"] = 30
    sm["beta"] = 25
    if sm.len != 3 or sm["beta"] != 25 or sm["delta"] != 0 or sm.len != 3 then return 26 end
    var sm_klen_sum = 0
    var sm_v_sum = 0
    for k, v in sm do
        sm_klen_sum += k.len()
        sm_v_sum += v
    end
    if sm_klen_sum != 33 or sm_v_sum != 65 then return 31 end
    var sm_k_only_len = 0
    for k in sm do sm_k_only_len += k.len() end
    if sm_k_only_len != 33 then return 32 end
    return 42
end
"#,
    );
}

// =========================================================================
// 2. Numeric edge cases & return types
// =========================================================================

#[test]
fn numeric_i64_wrapping_and_min_div_rem() {
    assert_three_way(
        r#"
pub fn main() -> i64
    let max: i64 = 9223372036854775807
    let min: i64 = max + 1
    let wrap_sub = min - 1
    let neg_min = -min
    let div_min = min / -1
    let rem_min = min % -1
    var score: i64 = 0
    if wrap_sub == max then score += 1 end
    if neg_min == min then score += 2 end
    if div_min == min then score += 4 end
    if rem_min == 0 then score += 8 end
    if (max * 2) == -2 then score += 16 end
    if (-7 / 2) == -3 and (-7 % 2) == -1 then score += 32 end
    return score
end
"#,
    );
}

#[test]
fn numeric_div_zero_and_rem_zero_traps() {
    assert_three_way("pub fn main() -> i64\n let z = 0\n return 42 / z\nend\n");
    assert_three_way("pub fn main() -> i64\n let z = 0\n return 42 % z\nend\n");
    assert_three_way(
        "pub fn main() -> u64\n let a: u64 = 42\n let z: u64 = 0\n return a / z\nend\n",
    );
    assert_three_way(
        "pub fn main() -> u64\n let a: u64 = 42\n let z: u64 = 0\n return a % z\nend\n",
    );
}

#[test]
fn numeric_shifts_and_signed_vs_unsigned() {
    assert_three_way(
        r#"
pub fn main() -> i64
    var score: i64 = 0
    let s65: i64 = 1 << 65
    let s64: i64 = 1 << 64
    let s_neg: i64 = 1 << -1
    let ashr: i64 = (-16) >> 2
    if s65 == 2 then score += 1 end
    if s64 == 1 then score += 2 end
    if s_neg == (-9223372036854775807 - 1) then score += 4 end
    if ashr == -4 then score += 8 end

    let u_max: u64 = (-1) as u64
    let u_one: u64 = 1
    let u_lshr: u64 = u_max >> u_one
    let u_div: u64 = u_max / 2
    let u_rem: u64 = u_max % 10
    if u_max > u_one then score += 16 end
    if u_lshr == (9223372036854775807 as u64) then score += 32 end
    if u_div == u_lshr then score += 64 end
    if u_rem == 5 then score += 128 end

    let big_u32: u32 = (1 as u32) << 40
    if (big_u32 as u64) == ((1 as u64) << 40) then score += 256 end
    return score
end
"#,
    );
}

#[test]
fn numeric_f64_ieee_and_saturating_casts() {
    assert_three_way(
        r#"
pub fn main() -> i64
    let zero: f64 = 0.0
    let pos_inf = 1.0 / zero
    let neg_inf = -1.0 / zero
    let nan = zero / zero
    let neg_zero = -0.0

    var score: i64 = 0
    if (nan == nan) == false and (nan != nan) == true then score += 1 end
    if (nan < 0.0) == false and (nan > 0.0) == false then score += 2 end
    if neg_zero == 0.0 then score += 4 end
    if (nan as i64) == 0 and (nan as u64) == 0 then score += 8 end
    if (pos_inf as i64) == 9223372036854775807 then score += 16 end
    if (neg_inf as i64) == (-9223372036854775807 - 1) then score += 32 end
    if (pos_inf as u64) == ((-1) as u64) then score += 64 end
    if (neg_inf as u64) == 0 and ((-5.5) as u64) == 0 then score += 128 end
    if (neg_zero as bool) == false and ((-0.5) as bool) == true then score += 256 end
    if ((-3.9) as i64) == -3 and (3.9 as u64) == 3 then score += 512 end
    if ((1.0e30 as u8) as u64) == 255 and ((1.0e30 as i32) as i64) == -1 then score += 1024 end
    if ((-1.5) as u8) as u64 == 0 and ((-1.0e30) as i32) as i64 == 0 then score += 2048 end
    return score
end
"#,
    );
}

#[test]
fn numeric_scalar_return_types() {
    assert_three_way("pub fn main() -> f64\n return 3.25 * 2.0\nend\n");
    assert_three_way("pub fn main() -> f64\n let z = 0.0\n return z / z\nend\n");
    assert_three_way("pub fn main() -> f64\n let z = 0.0\n return -1.0 / z\nend\n");
    assert_three_way("pub fn main() -> f32\n return 1.5 as f32\nend\n");
    assert_three_way("pub fn main() -> u64\n return (-5) as u64\nend\n");
    assert_three_way("pub fn main() -> bool\n return 10 > 3\nend\n");
    assert_three_way("pub fn main() -> unit\n let x = 1 + 2\n return\nend\n");
}

#[test]
fn numeric_narrow_u8_i32_f32_cross_type_casts_and_64bit_word_ops() {
    assert_three_way(
        r#"
pub fn main() -> i64
    var score: i64 = 0
    let a: u8 = 200
    let b: u8 = 100
    if ((a + b) as u64) == 300 then score += 1 end
    if (((a + b) as u64) as u8) as u64 == 44 then score += 2 end

    let x: i32 = 2000000000
    let y: i32 = 2000000000
    if ((x + y) as i64) == 4000000000 then score += 4 end
    if (((x + y) as i64) as i32) as i64 == -294967296 then score += 8 end

    let d: f64 = 1.0000001
    let f: f32 = d as f32
    if (f as f64) != d then score += 16 end

    let nan = 0.0 / 0.0
    if ((nan as i32) as i64) == 0 and ((nan as u8) as u64) == 0 then score += 32 end
    if ((300.7 as u8) as u64) == 44 then score += 64 end

    let neg: i64 = -1
    let as_u: u64 = neg as u64
    if (as_u as i64) == -1 then score += 128 end
    return score
end
"#,
    );
}

// =========================================================================
// 3. Short-circuiting with trap-capable RHS & side effects
// =========================================================================

#[test]
fn short_circuit_avoids_traps_and_effects() {
    assert_three_way(
        r#"
ref struct Counter
    hits: i64
end
fn bump(c: Counter) -> bool
    c.hits += 1
    return true
end
fn trap_val(c: Counter) -> i64
    c.hits += 10
    return 1 / 0
end
pub fn main() -> i64
    let a = [10, 20]
    let c = Counter{ hits = 0 }
    var score: i64 = 0
    if not (false and (1 / 0 == 0)) then score += 1 end
    if not (false && (a[99] == 0) && bump(c)) then score += 2 end
    if true or (a[99] == 0) or bump(c) then score += 4 end
    if true || (1 / 0 == 0) then score += 8 end

    let opt: ?i64 = 77
    let v1 = opt ?? (1 / 0)
    let v2 = opt ?? trap_val(c)
    if v1 == 77 and v2 == 77 and c.hits == 0 then score += 16 end

    let none_opt: ?i64 = nil
    let v3 = none_opt ?? 55
    if v3 == 55 then score += 32 end
    return score
end
"#,
    );
}

// =========================================================================
// 4. Strings & f-string formatting
// =========================================================================

#[test]
fn strings_concat_len_slice_and_utf8() {
    assert_three_way(
        r#"
pub fn main() -> i64
    var score: i64 = 0
    let a = "hello"
    let b = " world"
    let c = a + b
    if c == "hello world" and a != b then score += 1 end
    if c.len == 11 and c.len() == 11 then score += 2 end
    if c.slice(0, 5) == "hello" and c.slice(6, 11) == "world" then score += 4 end

    let u = "aé🦀b"
    if u.len == 8 and u.slice(1, 3) == "é" and u.slice(3, 7) == "🦀" then score += 8 end
    return score
end
"#,
    );
}

#[test]
fn strings_slice_traps() {
    assert_three_way(
        "pub fn main() -> i64\n let u = \"aé\"\n let s = u.slice(1, 2)\n return s.len\nend\n",
    );
    assert_three_way(
        "pub fn main() -> i64\n let u = \"abc\"\n let s = u.slice(2, 1)\n return s.len\nend\n",
    );
    assert_three_way(
        "pub fn main() -> i64\n let u = \"abc\"\n let s = u.slice(0, 4)\n return s.len\nend\n",
    );
    assert_three_way(
        "pub fn main() -> i64\n let u = \"abc\"\n let s = u.slice(-1, 2)\n return s.len\nend\n",
    );
}

// =========================================================================
// 5. Value vs Reference semantics, Slices, Optionals, Defaults
// =========================================================================

#[test]
fn mem_value_vs_ref() {
    assert_three_way(
        r#"
struct ValPt
    x: i64
    y: i64
end
struct Inner
    x: i64
    y: i64
end
struct Bag
    n: i64
    arr: [..]i64
    inn: Inner
end
ref struct RefPt
    x: i64
    y: i64
end
fn (self: ValPt) mutate_copy() -> i64
    var q = self
    q.x += 50
    return q.x
end
fn (self: RefPt) bump(delta: i64) -> i64
    self.x += delta
    return self.x
end
fn bump_val(p: ValPt) -> i64
    var q = p
    q.x += 100
    return q.x
end
pub fn main() -> i64
    var score: i64 = 0
    var v1 = ValPt{ x = 3, y = 4 }
    var v2 = v1
    v2.x = 99
    let r = bump_val(v1)
    let m = v1.mutate_copy()
    if v1.x == 3 and v2.x == 99 and r == 103 and m == 53 then score += 1 end

    let r1 = RefPt{ x = 10, y = 20 }
    let r2 = r1
    r2.x = 50
    let r3 = r1.bump(7)
    if r1.x == 57 and r2.x == 57 and r3 == 57 then score += 2 end

    var b1 = Bag{ n = 1, arr = [10], inn = Inner{ x = 2, y = 3 } }
    var b2 = b1
    b2.n = 99
    b2.arr.push(20)
    b2.inn.x = 77
    if b1.n == 1 and b1.arr.len == 2 and b1.arr[1] == 20 and b1.inn.x == 2 then score += 16 end
    return score
end
"#,
    );
}

#[test]
fn mem_nil_ref_deref_traps() {
    assert_three_way(
        "ref struct Node\n x: i64\nend\npub fn main() -> i64\n var n: Node = nil\n return n.x\nend\n",
    );
}

#[test]
fn mem_slices_views_and_traps() {
    assert_three_way(
        r#"
pub fn main() -> i64
    let a = [10, 20, 30, 40, 50]
    let s1 = a[1..4]
    let s2 = s1[1..=2]
    a[2] = 999
    s2[1] = 888
    if s1.len == 3 and s2.len == 2 and s1[1] == 999 and a[3] == 888 then
        return 42
    end
    return 0
end
"#,
    );
    assert_three_way(
        "pub fn main() -> i64\n let a = [1, 2, 3]\n let s = a[1..4]\n return s.len\nend\n",
    );
    assert_three_way(
        "pub fn main() -> i64\n let a = [1, 2, 3]\n let s = a[0..=3]\n return s.len\nend\n",
    );
    assert_three_way("pub fn main() -> i64\n let a = [1, 2]\n a[2] = 9\n return 0\nend\n");
}

#[test]
fn uninit_defaults_and_omitted_struct_fields() {
    assert_three_way(
        r#"
enum E
    A
    B
end
ref struct R
    v: i64
end
struct S
    i: i64
    b: bool
    f: f64
    s: str
    e: E
    o: ?i64
    r: R
    sl: []i64
    arr: [..]i64
    mp: [i64]i64
end
pub fn main() -> i64
    var x: S
    var score: i64 = 0
    if x.i == 0 and x.b == false and x.f == 0.0 and x.s == "" then score += 1 end
    if x.e == .A and x.o == nil and x.r == nil then score += 2 end
    if x.sl.len == 0 and x.arr.len == 0 and x.mp.len == 0 then score += 4 end
    let x2 = S{ i = 9 }
    if x2.i == 9 and x2.s == "" and x2.arr.len == 0 then score += 8 end
    return score
end
"#,
    );
}

#[test]
fn optionals_lifting_capture_and_coalesce() {
    assert_three_way(
        r#"
struct Boxed
    opt: ?i64
end
fn take_opt(x: ?i64) -> i64
    if x |v| then
        return v * 2
    else
        return -1
    end
end
fn ret_lifted(v: i64) -> ?i64
    return v + 5
end
pub fn main() -> i64
    var score: i64 = 0
    var o: ?i64 = 10
    if o |v| then score += v end
    o = nil
    if o |v| then score += 1000 else score += 1 end
    score += take_opt(20)
    score += take_opt(nil)
    let b = Boxed{ opt = 7 }
    score += b.opt ?? 0
    let rl = ret_lifted(3)
    score += rl ?? 0
    return score
end
"#,
    );
}

// =========================================================================
// 6. Collections & loops (ranges, array length capture, map misses)
// =========================================================================

#[test]
fn loops_ranges_and_captured_array_len() {
    assert_three_way(
        r#"
ref struct Counter
    n: i64
end
fn lo_fn(c: Counter) -> i64
    c.n += 1
    return 1
end
fn hi_fn(c: Counter) -> i64
    c.n += 10
    return 5
end
pub fn main() -> i64
    let c = Counter{ n = 0 }
    var sum: i64 = 0
    for i in lo_fn(c)..hi_fn(c) do sum += i end  // 1+2+3+4 = 10, c.n = 11
    for i in 1..=5 do sum += i end                // +15 = 25
    for i in 5..3 do sum += 100 end               // empty
    for i in 5..=4 do sum += 100 end              // empty
    for i in -2..=1 do sum += i end               // -2-1+0+1 = -2 => 23

    let arr = [10, 20, 30]
    var idx_sum: i64 = 0
    for i, x in arr do
        idx_sum += i * 100 + x
        arr.push(999)
    end
    return c.n * 1000000 + sum * 1000 + idx_sum + arr.len
end
"#,
    );
}

#[test]
fn maps_miss_zero_values_scalar_str_ref_and_multifield_struct() {
    assert_three_way(
        r#"
ref struct RefVal
    tag: i64
end
struct MultiVal
    a: i64
    b: str
    c: bool
end
pub fn main() -> i64
    var score: i64 = 0
    var mi: [i64]i64 = {}
    if mi[1] == 0 and mi.len == 0 then score += 1 end

    var ms: [str]str = {}
    let s_miss = ms["nope"]
    if s_miss == "" and s_miss.len == 0 and ms.len == 0 then score += 2 end

    var mr: [str]RefVal = {}
    let r_miss = mr["nope"]
    if r_miss == nil and mr.len == 0 then score += 4 end

    var mv: [str]MultiVal = {}
    let v_miss = mv["nope"]
    if v_miss.a == 0 and v_miss.b == "" and v_miss.c == false and mv.len == 0 then
        score += 8
    end

    mv["k"] = MultiVal{ a = 7, b = "ok", c = true }
    let v_hit = mv["k"]
    if v_hit.a == 7 and v_hit.b == "ok" and v_hit.c == true and mv.len == 1 then
        score += 16
    end
    return score
end
"#,
    );
}

#[test]
fn value_struct_field_access_general_exprs_and_arc_cleanup() {
    assert_three_way(
        r#"
struct S
    label: str
    items: [..]i64
    a: i64
end
fn make_s(tag: i64) -> S
    var s = "dyn_heap_string_3_12345678901234567890"
    if tag == 2 then
        s = "dyn_heap_string_2_12345678901234567890"
    end
    return S{
        label = s,
        items = [tag, tag + 1],
        a = tag * 10 + 7,
    }
end
pub fn main() -> i64
    var score: i64 = 0

    var ms: [str]S = {}
    ms["k"] = S{
        label = "map_str_" + "1_12345678901234567890",
        items = [10, 20],
        a = 42,
    }
    if ms["k"].a == 42 and ms["miss"].a == 0 and ms["miss"].label == "" and ms.len == 1 then
        score += 1
    end
    if ms["k"].label == "map_str_1_12345678901234567890" then score += 32 end

    var mi: [i64]S = {}
    mi[5] = S{
        label = "int_map_" + "5_12345678901234567890",
        items = [30],
        a = 99,
    }
    if mi[5].a == 99 and mi[99].a == 0 and mi.len == 1 then score += 2 end

    if make_s(3).a == 37 and make_s(2).label == "dyn_heap_string_2_12345678901234567890" then
        score += 4
    end

    let arr = [
        S{ label = "heap_allocated_slice_elem_0_1234567890", items = [1], a = 11 },
        S{ label = "heap_allocated_slice_elem_1_1234567890", items = [2], a = 22 },
    ]
    let sl = arr[0..2]
    if sl[0].a == 11 and sl[1].a == 22 then score += 8 end

    let s = S{ label = "heap_allocated_paren_local_1234567890", items = [3], a = 55 }
    if (s).a == 55 and (make_s(4)).a == 47 then score += 16 end

    return score
end
"#,
    );
}

// =========================================================================
// 7. Control flow, recursion, match, precedence, named-arg eval order
// =========================================================================

#[test]
fn control_flow_nested_loops_recursion_match_and_prec() {
    assert_three_way(
        r#"
const BASE: i64 = 10
const DERIVED: i64 = BASE * 3 + 2
enum Color
    Red
    Green
    Blue
end
fn fib(n: i64) -> i64
    if n <= 1 then return n end
    return fib(n - 1) + fib(n - 2)
end
fn classify(x: i64) -> i64
    if x == 1 then
        return 100
    elif x == 2 then
        return 200
    elseif x == 3 then
        return 300
    else
        if x == 4 then
            return 400
        end
        return 500
    end
end
fn match_color(c: Color) -> i64
    var out: i64 = 0
    match c
        case .Red => out = 10
        case .Green => out = 20
        case _ => out = 30
    end
    return out
end
pub fn main() -> i64
    var total: i64 = 0
    var i: i64 = 0
    while i < 4 do
        i += 1
        if i == 2 then continue end
        var j: i64 = 0
        while j < 5 do
            j += 1
            if j == 3 then break end
            total += i * 10 + j
        end
    end
    var m: i64 = 0
    match 2
        case 2 => m += 100
        case 2 => m += 999
        case _ => m += 1
    end
    match 99
        case 1 => m += 999
    end
    var prec: i64 = 0
    if DERIVED == 32 then prec += 1 end
    if (true or false and false) == true then prec += 2 end
    if (1 | 2 ^ 3 & 1) == (1 | (2 ^ (3 & 1))) then prec += 4 end
    if ~0 == -1 then prec += 8 end
    let cls = classify(1) + classify(2) + classify(3) + classify(4) + classify(5)
    return total + fib(7) + m + match_color(Color.Green) + match_color(.Blue) + prec + cls
end
"#,
    );
}

#[test]
fn eval_order_named_args_methods_and_literals() {
    assert_three_way(
        r#"
ref struct Log
    val: i64
end
struct Pair
    x: i64
    y: i64
end
fn (self: Log) combine(a: i64, b: i64, c: i64) -> i64
    return self.val * 1000 + a * 100 + b * 10 + c
end
fn push_digit(log: Log, d: i64) -> i64
    log.val = log.val * 10 + d
    return d
end
fn get_log(log: Log) -> Log
    log.val = log.val * 10 + 9
    return log
end
pub fn main() -> i64
    let log = Log{ val = 0 }
    let res = get_log(log).combine(c = push_digit(log, 3), a = push_digit(log, 1), b = push_digit(log, 2))
    let log2 = Log{ val = 0 }
    let p = Pair{ y = push_digit(log2, 1), x = push_digit(log2, 2) }
    let a = [push_digit(log2, 3), push_digit(log2, 4)]
    return res + log.val + log2.val + p.x - p.x + a[0] - a[0]
end
"#,
    );
}

#[test]
fn oracle_rejects_non_core_and_guards_fuel_stack() {
    let unsupported = [
        "import std.io\npub fn main() -> i64\n return 0\nend\n",
        "interface Show\n fn show() -> i64\nend\npub fn main() -> i64\n return 0\nend\n",
        "inline fn f() -> i64\n return 1\nend\npub fn main() -> i64\n return f()\nend\n",
        "fn f(a: i64 = 1) -> i64\n return a\nend\npub fn main() -> i64\n return f()\nend\n",
        "struct S\n x: i64 = 1\nend\npub fn main() -> i64\n return 0\nend\n",
        "enum E\n A(i64)\nend\npub fn main() -> i64\n return 0\nend\n",
        "pub fn main() -> i64\n while true do\n break 1\n end\n return 0\nend\n",
        "pub fn main() -> i64\n match 1\n case 1 if true => return 1\n end\n return 0\nend\n",
        "pub fn main() -> i64\n let x: !i64 = 1\n return 0\nend\n",
        "pub fn main() -> i64\n let f = |x: i64| x + 1\n return 0\nend\n",
        "pub fn main() -> i64\n let x = if true then 1 else 2 end\n return x\nend\n",
    ];
    for src in unsupported {
        assert!(
            matches!(run_oracle(src), OracleOutcome::Unsupported(_)),
            "expected Unsupported for:\n{src}"
        );
    }
    assert!(matches!(
        run_oracle("pub fn main() -> i64\n while true do end\n return 0\nend\n"),
        OracleOutcome::Trap(TrapKind::Fuel)
    ));
    assert!(matches!(
        run_oracle(
            "fn inf(n: i64) -> i64\n return inf(n + 1)\nend\npub fn main() -> i64\n return inf(0)\nend\n"
        ),
        OracleOutcome::Trap(TrapKind::StackOverflow)
    ));
}

// =========================================================================
// 8. Isolated Compiler/VM Divergences vs CORE_SEMANTICS.md
// =========================================================================

#[test]
fn trap_with_live_arc_objects() {
    fn assert_trap(src: &str) {
        let outcome = diff_three_way(src);
        assert!(oracle::ExpectedOutcome::Trap(TrapKind::TrapOob).matches(&outcome), "{outcome:?}");
    }
    assert_trap(
        r#"
pub fn main() -> i64
    let s = "heap_allocated_string_longer_than_sso_buffer_1234567890"
    let z = 0
    return s.len + (1 / z)
end
"#,
    );
    assert_trap(
        r#"
ref struct Node
    x: i64
end
fn inner(xs: [..]i64) -> i64
    let n = Node{ x = 5 }
    return n.x + xs[99]
end
pub fn main() -> i64
    let xs = [1, 2, 3]
    let m: [str]i64 = {}
    m["heap_key_longer_than_sso_1234567890"] = 42
    return inner(xs) + m["heap_key_longer_than_sso_1234567890"]
end
"#,
    );
    assert!(matches!(
        diff_three_way("pub fn main() -> i64\n return 1 + 2\nend\n"),
        DiffOutcome::AgreeOk {
            bits: 3,
            ..
        }
    ));
}

#[test]
fn divergence_nan_cast_to_bool() {
    assert_three_way(
        "pub fn main() -> bool\n let z = 0.0\n let nan = z / z\n return nan as bool\nend\n",
    );
}

#[test]
fn divergence_u8_same_type_narrowing_cast_after_arith() {
    assert_three_way(
        "pub fn main() -> u64\n let a: u8 = 200\n let b: u8 = 100\n return ((a + b) as u8) as u64\nend\n",
    );
}

#[test]
fn divergence_i32_same_type_narrowing_cast_after_arith() {
    assert_three_way(
        "pub fn main() -> i64\n let x: i32 = 2000000000\n let y: i32 = 2000000000\n return ((x + y) as i32) as i64\nend\n",
    );
}

#[test]
fn divergence_f32_same_type_rounding_cast_after_arith() {
    assert_three_way(
        "pub fn main() -> i64\n let a: f32 = 1.0\n let b: f32 = 1.0e-8\n let c: f32 = (a + b) as f32\n if (c as f64) == 1.0 then return 1 end\n return 0\nend\n",
    );
}

#[test]
fn divergence_simple_assign_rhs_before_target_eval_order() {
    let src = r#"
ref struct Log
    seq: i64
end
fn idx(log: Log, v: i64) -> i64
    log.seq = log.seq * 10 + v
    return 0
end
fn rhs(log: Log, v: i64) -> i64
    log.seq = log.seq * 10 + v
    return 42
end
pub fn main() -> i64
    let a = [0, 0]
    let log = Log{ seq = 0 }
    a[idx(log, 1)] = rhs(log, 2)
    return log.seq * 100 + a[0]
end
"#;
    assert_three_way(src);
    assert!(matches!(
        diff_three_way(src),
        DiffOutcome::AgreeOk {
            bits: 1242,
            ..
        }
    ));
}

#[test]
fn divergence_compound_assign_target_before_rhs_eval_order() {
    let src = r#"
ref struct Log
    seq: i64
end
fn idx(log: Log, v: i64) -> i64
    log.seq = log.seq * 10 + v
    return 0
end
fn rhs(log: Log, v: i64) -> i64
    log.seq = log.seq * 10 + v
    return 5
end
pub fn main() -> i64
    let a = [10]
    let log = Log{ seq = 0 }
    a[idx(log, 1)] += rhs(log, 2)
    return log.seq * 100 + a[0]
end
"#;
    assert_three_way(src);
    assert!(matches!(
        diff_three_way(src),
        DiffOutcome::AgreeOk {
            bits: 1215,
            ..
        }
    ));
}

#[test]
fn compound_assign_maps_hit_miss_and_eval_order() {
    let src = r#"
ref struct Log
    seq: i64
end
fn key_i(log: Log, v: i64, k: i64) -> i64
    log.seq = log.seq * 10 + v
    return k
end
fn key_s(log: Log, v: i64, k: str) -> str
    log.seq = log.seq * 10 + v
    return k
end
fn rhs_i(log: Log, v: i64, d: i64) -> i64
    log.seq = log.seq * 10 + v
    return d
end
pub fn main() -> i64
    let log = Log{ seq = 0 }
    var mi: [i64]i64 = { 1 = 100 }
    mi[key_i(log, 1, 1)] += rhs_i(log, 2, 23)
    mi[key_i(log, 3, 2)] += rhs_i(log, 4, 7)

    var ms: [str]i64 = { "hit" = 50 }
    ms[key_s(log, 5, "hit")] -= rhs_i(log, 6, 8)
    ms[key_s(log, 7, "miss")] += rhs_i(log, 8, 9)

    return log.seq * 1000000 + mi[1] * 1000 + mi[2] * 100 + ms["hit"] + ms["miss"]
end
"#;
    assert_three_way(src);
    assert!(matches!(
        diff_three_way(src),
        DiffOutcome::AgreeOk {
            bits: 12345678123751,
            ..
        }
    ));
}

#[test]
fn assign_ref_array_elem_and_map_struct_field_lvalues() {
    assert_three_way(
        r#"
struct ValS
    label: str
    x: i64
    y: i64
end
ref struct RefS
    x: i64
    arr: [..]i64
    pts: [..]ValS
end
ref struct Log
    seq: i64
end
fn step(log: Log, tag: i64, out: i64) -> i64
    log.seq = log.seq * 10 + tag
    return out
end
pub fn main() -> i64
    let log = Log{ seq = 0 }
    let r = RefS{
        x = 5,
        arr = [10, 20],
        pts = [ValS{ label = "elem_" + "0_12345678901234567890", x = 1, y = 2 }],
    }
    r.arr[step(log, 1, 1)] += step(log, 2, 3)
    r.pts[step(log, 3, 0)].x = step(log, 4, 41)
    r.pts[0].y += 5

    var mi: [i64]ValS = {
        7 = ValS{ label = "int_" + "7_12345678901234567890", x = 10, y = 20 },
    }
    mi[7].x = 1
    mi[8].x = 2
    mi[8].y += 6

    var ms: [str]ValS = {
        "k" = ValS{ label = "str_" + "9_12345678901234567890", x = 30, y = 40 },
    }
    ms["k"].x = 3
    ms["miss"].x = 4

    var mr: [str]RefS = {
        "r" = RefS{ x = 70, arr = [1], pts = [] },
    }
    mr["r"].x += 12

    var score: i64 = 0
    if r.arr[1] == 23 and r.pts[0].x == 41 and r.pts[0].y == 7 then score += 1 end
    if log.seq == 1234 then score += 2 end
    if mi[7].x == 1 and mi[7].y == 20 and mi[8].x == 2 and mi[8].y == 6 then score += 4 end
    if ms["k"].x == 3 and ms["k"].label == "str_9_12345678901234567890" and ms["miss"].x == 4 and ms["miss"].label == "" then
        score += 8
    end
    if mr["r"].x == 82 then score += 16 end

    ms["k"].label = "replacement heap string"
    ms["new"].label = "inserted heap string"
    if ms["k"].label == "replacement heap string" and ms["k"].y == 40 and ms["new"].label == "inserted heap string" and ms["new"].y == 0 then
        score += 32
    end
    return score
end
"#,
    );
}

#[test]
fn match_constant_negative_enum_qualified_patterns() {
    assert_three_way(
        r#"
enum Color
    Red
    Green
    Blue
end
const MAGIC: i64 = 77
const NEG_MAGIC: i64 = -9
const FAVORITE: Color = Color.Blue

fn classify_int(x: i64) -> i64
    match x
        case -2 => return 20
        case -1 => return 10
        case MAGIC => return 30
        case NEG_MAGIC => return 40
        case 0 => return 5
        case _ => return 99
    end
    return 0
end

fn classify_color(c: Color) -> i64
    match c
        case Color.Red => return 1
        case .Green => return 2
        case FAVORITE => return 4
        case _ => return 0
    end
    return 0
end

pub fn main() -> i64
    var acc: i64 = 0
    acc += classify_int(-2)
    acc += classify_int(-1)
    acc += classify_int(77)
    acc += classify_int(-9)
    acc += classify_int(123)
    acc += classify_color(Color.Red) * 1000
    acc += classify_color(.Green) * 1000
    acc += classify_color(Color.Blue) * 1000
    return acc
end
"#,
    );
}

#[test]
fn loop_phi_mixes_owned_and_borrowed_strings() {
    let outcome = diff_three_way(
        r#"
pub fn main() -> i64
    let arr = ["borrowed heap string"]
    var s: str = "initial heap " + "string"
    var t: str = arr[0]
    var score: i64 = 0
    for i in 0..4 do
        if i % 2 == 0 then
            s = arr[0]
            t = t + "x"
        end
        score += s.len + t.len
    end
    return score + s.len + t.len
end
"#,
    );
    assert!(matches!(outcome, DiffOutcome::AgreeOk { .. }), "{outcome:?}");
}

#[test]
fn map_str_overwrite_does_not_leak() {
    let outcome = diff_three_way(
        r#"
pub fn main() -> i64
    var ms: [str]str = {"k" = "initial heap " + "value one"}
    var mi: [i64]str = {1 = "initial int-key " + "value one"}
    for i in 0..4 do
        ms["k"] = "updated heap " + "string value"
        mi[1] = "updated int-key " + "string value"
    end
    return ms["k"].len + mi[1].len
end
"#,
    );
    assert!(matches!(outcome, DiffOutcome::AgreeOk { .. }), "{outcome:?}");
}

#[test]
fn map_item_overwrite_does_not_leak() {
    assert_three_way(
        r#"
struct Item
    label: str
    tag: i64
end

pub fn main() -> i64
    var mi: [i64]Item = {1 = Item{ label = "initial heap " + "item one", tag = 1 }}
    var ms: [str]Item = {"k" = Item{ label = "initial str-key " + "item one", tag = 2 }}
    var acc: i64 = 0
    for i in 0..4 do
        let a = Item{ label = "updated int-key " + "heap string", tag = i + 10 }
        let b = Item{ label = "updated str-key " + "heap string", tag = i + 20 }
        mi[1] = a
        ms["k"] = b
        acc += mi[1].label.len + mi[1].tag + ms["k"].label.len + ms["k"].tag
    end
    return acc
end
"#,
    );
}

#[test]
fn map_get_coalesce_str_sso_and_heap() {
    assert_three_way(
        r#"
pub fn main() -> i64
    var mi: [i64]str = {
        1 = "sso",
        2 = "heap string " + "stored in int map"
    }
    var ms: [str]str = {
        "a" = "ok",
        "b" = "heap string " + "stored in str map"
    }
    let h1 = mi.get(1) ?? "fallback"
    let h2 = mi.get(2) ?? ("heap " + "fallback value")
    let m1 = mi.get(99) ?? "miss-sso"
    let m2 = mi.get(98) ?? ("miss heap " + "fallback str")

    let sh1 = ms.get("a") ?? "fallback"
    let sh2 = ms.get("b") ?? ("heap " + "fallback value")
    let sm1 = ms.get("z") ?? "miss-sso"
    let sm2 = ms.get("y") ?? ("miss heap " + "fallback str")

    // Mutate and overwrite maps while previously coalesced strings are still live.
    mi[1] = "overwritten " + "heap string 1"
    mi[2] = "x"
    ms["a"] = "overwritten " + "heap string 2"
    ms["b"] = "y"

    return h1.len + h2.len + m1.len + m2.len
        + sh1.len + sh2.len + sm1.len + sm2.len
        + mi[1].len + mi[2].len + ms["a"].len + ms["b"].len
end
"#,
    );
}

#[test]
fn phase5_shadowing_across_blocks_if_cap_while_for() {
    assert_three_way(
        r#"
pub fn main() -> i64
    var acc: i64 = 0
    let x: i64 = 100
    if true then
        let x: str = "shadowed-heap-string"
        acc += x.len
    end
    acc += x

    let cap: i64 = 11
    let opt: ?i64 = 22
    if opt |cap| then
        acc += cap
    end
    acc += cap

    var i: i64 = 50
    for i in 0..5 do
        acc += i
    end
    acc += i

    var w: i64 = 0
    while w < 3 do
        let i: str = "abc"
        acc += i.len
        w += 1
    end
    acc += i
    return acc
end
"#,
    );
}

#[test]
fn phase5_loop_break_continue_early_return_live_arc() {
    assert_three_way(
        r#"
ref struct Node
    tag: i64
    label: str
end
fn worker(limit: i64) -> i64
    var sum: i64 = 0
    for i in 0..limit do
        let s = "heap-prefix-" + "suffix"
        let arr: [..]i64 = [i, i + 1, i + 2]
        let node = Node{ tag = i, label = s }
        if i == 2 then
            continue
        end
        if i == 5 then
            break
        end
        if i == 4 and limit == 10 then
            return sum + arr.len + node.label.len
        end
        sum += node.tag + arr[1] + s.len
    end
    return sum
end
pub fn main() -> i64
    return worker(4) + worker(10)
end
"#,
    );
}

#[test]
fn phase5_cross_fn_arc_struct_and_optional_passing() {
    assert_three_way(
        r#"
struct Item
    label: str
    count: i64
end
fn make_opt(flag: bool, s: str) -> ?Item
    if !flag then
        return nil
    end
    return Item{ label = s + "-ok", count = s.len }
end
fn consume(x: ?Item) -> i64
    if x |it| then
        return it.label.len + it.count
    end
    return -1
end
pub fn main() -> i64
    let a = make_opt(true, "long-heap-string-payload")
    let b = make_opt(false, "ignored")
    return consume(a) + consume(b)
end
"#,
    );
}

#[test]
fn phase5_self_assign_and_nested_arc_containers() {
    assert_three_way(
        r#"
struct Item
    name: str
    val: i64
end
struct Bundle
    list: [..]str
    dict: [str]str
end
ref struct Chain
    val: i64
    child: ?Chain
end
pub fn main() -> i64
    var arr: [..]Item = [
        Item{ name = "heap-item-" + "zero", val = 10 },
        Item{ name = "heap-item-" + "one", val = 20 }
    ]
    arr[0] = arr[0]
    arr[1] = arr[0]

    let c2 = Chain{ val = 2, child = nil }
    let c1 = Chain{ val = 1, child = c2 }
    c1.child = c1.child

    var nested: [..][..]str = [["a", "heap-string-" + "01"], ["b"]]
    nested[0].push("heap-string-" + "02")
    let b = Bundle{
        list = ["x", "heap-string-" + "bundle"],
        dict = { "k" = "heap-map-" + "val" }
    }
    var child_sum: i64 = 0
    if c1.child |ch| then
        child_sum = ch.val
    end
    return arr[0].name.len + arr[1].val + child_sum + nested[0][2].len + b.list[1].len + b.dict["k"].len
end
"#,
    );
}

#[test]
fn phase5_optional_str_containers_nil_and_heap_overwrites() {
    assert_three_way(
        r#"
pub fn main() -> i64
    var arr: [..]?str = [nil, "sso", "heap-str-" + "initial"]
    arr[0] = "heap-str-" + "fill-nil"
    arr[1] = nil
    arr[2] = "heap-str-" + "replaced"

    var mp: [str]?str = {
        "a" = nil,
        "b" = "heap-map-" + "init"
    }
    mp["a"] = "heap-map-" + "filled"
    mp["b"] = nil
    mp["c"] = "sso"

    var acc: i64 = 0
    for item in arr do
        acc += (item ?? "none").len
    end
    for k, v in mp do
        acc += k.len + (v ?? "nil").len
    end
    return acc
end
"#,
    );
}

#[test]
fn phase5_slice_escaping_and_map_rehash_64_plus() {
    assert_three_way(
        r#"
fn make_tail_slice() -> []i64
    var src: [..]i64 = [10, 20, 30, 40, 50]
    return src[2..5]
end
pub fn main() -> i64
    let sl = make_tail_slice()
    var sum: i64 = 0
    for v in sl do
        sum += v
    end

    var m: [i64]str = nil
    for i in 0..80 do
        m[i] = "heap-entry-" + "payload"
    end
    for i in 0..40 do
        m[i] = "updated"
    end
    var map_acc: i64 = 0
    for k, v in m do
        map_acc += k + v.len
    end
    return sum + m.len + map_acc
end
"#,
    );
}

#[test]
fn phase5_high_register_pressure_245() {
    let mut src = String::from("pub fn main() -> i64\n");
    for i in 0..180 {
        src.push_str(&format!("    let v{i}: i64 = {}\n", i + 1));
    }
    src.push_str("    var sum: i64 = 0\n");
    for i in 0..180 {
        src.push_str(&format!("    sum += v{i}\n"));
    }
    src.push_str("    return sum\nend\n");
    assert_three_way(&src);
}
