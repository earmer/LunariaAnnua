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
