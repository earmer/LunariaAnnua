//! Semantic preservation tests for IR optimizations (BCE, LICM, SROA edge cases).
//!
//! Every case is compiled and executed twice — once with all optional passes enabled
//! and once with them disabled — to verify the `CompileOptions::optimize` gate does not
//! change observable results. Mandatory passes (ARC elision, regalloc, emission) run in
//! both modes.

use lunaria_compiler::{CompileOptions, compile_source_with_options};
use lunaria_vm::{LBC_MAGIC, Module, Vm, VmStatus};

fn run_with_options(src: &str, optimize: bool) -> (VmStatus, u64) {
    let options = CompileOptions {
        optimize,
        ..CompileOptions::default()
    };
    let out = compile_source_with_options("test", src, options).unwrap_or_else(|e| {
        panic!("compilation failed (optimize={optimize}): {}", e.to_json().unwrap_or_default());
    });
    assert_eq!(&out.bytecode[0..4], &LBC_MAGIC.to_be_bytes());
    let decoded = Module::decode(&out.bytecode).expect("valid .lbc decode");
    let mut vm = Vm::new(&decoded);
    let status = vm.run(0);
    assert_eq!(vm.arc_live_count(), 0, "ARC leak detected (optimize={optimize}):\n{src}");
    (status, vm.reg(0).expect("r0 present"))
}

fn assert_opt_equivalence(src: &str, status: VmStatus, result: u64) {
    let optimized = run_with_options(src, true);
    let unoptimized = run_with_options(src, false);
    assert_eq!(optimized, (status, result), "optimized run differed");
    assert_eq!(unoptimized, (status, result), "unoptimized run differed");
    assert_eq!(optimized, unoptimized, "optimization changed observable result");
}

#[test]
fn bce_does_not_trap_on_empty_loop_with_bitmask() {
    let src = r#"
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
"#;
    assert_opt_equivalence(src, VmStatus::Ok, 0);
}

#[test]
fn bce_still_traps_on_negative_array_index() {
    assert_opt_equivalence(
        "pub fn main() -> i64\n let a = [10, 20, 30]\n let idx = -1\n return a[idx]\nend\n",
        VmStatus::TrapOob,
        0,
    );
}

#[test]
fn licm_preserves_semantics_with_aliased_push_in_loop() {
    let src = r#"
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
"#;
    assert_opt_equivalence(src, VmStatus::Ok, 91);
}

#[test]
fn sroa_preserves_struct_reassignment_in_loop() {
    let src = r#"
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
"#;
    assert_opt_equivalence(src, VmStatus::Ok, 1127);
}

#[test]
fn leaf_inlining_gate_preserves_result() {
    let src = r#"
fn sum(a: i64, b: i64) -> i64
    return a + b
end
pub fn main() -> i64
    return sum(17, 25)
end
"#;
    assert_opt_equivalence(src, VmStatus::Ok, 42);
}

#[test]
fn leaf_inlining_preserves_named_argument_ordering() {
    let src = r#"
fn sub(a: i64, b: i64) -> i64
    return a * 10 - b
end
pub fn main() -> i64
    return sub(b = 3, a = 5)
end
"#;
    assert_opt_equivalence(src, VmStatus::Ok, 47);
}

#[test]
fn logical_and_or_short_circuits_nil_ref_field_access() {
    let src = r#"
ref struct Node
    x: i64
end
@arena
struct ArenaNode
    x: i64
end
pub fn main() -> i64
    var r: Node = nil
    var a: ArenaNode = nil
    var score: i64 = 0
    if r != nil and r.x == 1 then
        score += 100
    end
    if r == nil or r.x == 1 then
        score += 10
    end
    if a != nil and a.x == 1 then
        score += 100
    end
    if a == nil or a.x == 1 then
        score += 1
    end
    return score
end
"#;
    assert_opt_equivalence(src, VmStatus::Ok, 11);
}

#[test]
fn hash_and_linear_maps_have_unified_len_iteration_and_miss_semantics() {
    let src = r#"
pub fn main() -> i64
    // Hash-map path: [i64]i64
    var hi: [i64]i64 = {}
    if hi.len != 0 or len(hi) != 0 or hi.len() != 0 then return 1 end
    if hi[99] != 0 then return 2 end
    if hi.len != 0 then return 3 end
    if hi.get(99) != nil then return 4 end
    var empty_hi_count = 0
    for _, _ in hi do
        empty_hi_count += 1
    end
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

    // Linear-map path: [str]i64
    var sm: [str]i64 = {}
    if sm.len != 0 or len(sm) != 0 or sm.len() != 0 then return 21 end
    if sm["missing"] != 0 then return 22 end
    if sm.len != 0 then return 23 end
    if sm.get("missing") != nil then return 24 end
    var empty_sm_count = 0
    for _, _ in sm do
        empty_sm_count += 1
    end
    if empty_sm_count != 0 then return 25 end

    sm["alpha"] = 10
    sm["beta"] = 20
    sm["gamma_heap_allocated_key"] = 30
    sm["beta"] = 25
    if sm.len != 3 or len(sm) != 3 or sm.len() != 3 then return 26 end
    if sm["alpha"] != 10 or sm["beta"] != 25 or sm["gamma_heap_allocated_key"] != 30 then return 27 end
    if sm["delta"] != 0 or sm.len != 3 then return 28 end

    var sm_hit = 0
    if sm.get("beta") |v| then sm_hit = v end
    if sm_hit != 25 then return 29 end
    if sm.get("delta") != nil then return 30 end

    var sm_klen_sum = 0
    var sm_v_sum = 0
    var sm_entries = 0
    for k, v in sm do
        sm_klen_sum += k.len()
        sm_v_sum += v
        sm_entries += 1
    end
    if sm_entries != 3 or sm_klen_sum != 33 or sm_v_sum != 65 then return 31 end

    var sm_k_only_len = 0
    var sm_k_count = 0
    for k in sm do
        sm_k_only_len += k.len()
        sm_k_count += 1
    end
    if sm_k_count != 3 or sm_k_only_len != 33 then return 32 end

    return 42
end
"#;
    assert_opt_equivalence(src, VmStatus::Ok, 42);
}
