//! Semantic preservation tests for IR optimizations (BCE, LICM, SROA edge cases).

mod common;

use common::{execute_source, run_source};
use lunaria_vm::VmStatus;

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
    assert_eq!(run_source(src), 0);
}

#[test]
fn bce_still_traps_on_negative_array_index() {
    execute_source(
        "pub fn main() -> i64\n let a = [10, 20, 30]\n let idx = -1\n return a[idx]\nend\n",
        VmStatus::TrapOob,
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
    assert_eq!(run_source(src), 91);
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
    assert_eq!(run_source(src), 1127);
}
