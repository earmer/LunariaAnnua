//! End-to-end ARC lifecycle, zero-leak invariants, arena allocation, and heap-string memory tests.

mod common;

use common::run_source;
use lunaria_compiler::compile_source;
use lunaria_vm::{Module, Vm, VmConfig, VmStatus};

#[test]
fn bounded_memory_arc_loop_reclaims_all_temporaries() {
    let src = r#"
ref struct Boxed
    x: i64
    y: i64
end

pub fn main() -> i64
    var i: i64 = 0
    var sum: i64 = 0
    while i < 2000 do
        let a = [i, i + 1, i + 2]
        var m: [i64]i64 = { 1 = i, 2 = i + 1 }
        let b = Boxed{ x = i, y = i + 3 }
        sum += a[0] + b.x
        i += 1
    end
    return sum
end
"#;
    // sum_{i=0}^{1999} 2*i = 3_998_000
    assert_eq!(run_source(src), 3_998_000);
}

#[test]
fn source_arena_alloc_aliasing_copy_and_oom_trap() {
    let src = r#"
struct Pair
    x: i64
    y: i64
end
arena struct Draw
    p: Pair
    flags: i64
end
fn make() -> Draw
    return arena_alloc(Draw{ p = Pair{ x = 3, y = 7 } })
end
pub fn main() -> i64
    let d = make()
    let alias = d
    alias.p.y += 5
    let copy = arena_alloc(d)
    copy.p.y -= 2
    d.flags = 1
    return d.p.y * 100 + copy.p.y * 10 + d.flags
end
"#;
    let out = compile_source("arena", src).expect("arena source compiles");
    let module = Module::decode(&out.bytecode).expect("valid .lbc");
    let mut vm = Vm::new(&module);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(1301));
    assert_eq!(vm.frame_arena().used(), 48);
    assert_eq!(vm.arc_heap().live_count(), 0);

    let mut oom_vm = Vm::with_config(
        &module,
        VmConfig {
            arena_capacity: 24,
            arena_max_bytes: 24,
            ..Default::default()
        },
    );
    assert_eq!(oom_vm.run(0), VmStatus::TrapOom);
    assert_eq!(oom_vm.frame_arena().used(), 24);
}

#[test]
fn arc_early_exit_loop_zero_leaks() {
    let src = r#"
ref struct Item
    v: i64
end
fn find_target(limit: i64) -> i64
    var i: i64 = 0
    while i < limit do
        let it = Item{ v = i }
        let arr = [i, i + 1]
        let s = "heap_string_over_14_bytes_" + "suffix"
        i += 1
        if i == 2 then
            continue
        end
        if i == 4 then
            return it.v + arr[1] + s.len()
        end
        if i == 10 then
            break
        end
    end
    return -1
end
pub fn main() -> i64
    return find_target(20)
end
"#;
    assert_eq!(run_source(src), 39);
}

#[test]
fn arc_external_array_push_in_loop_zero_leaks() {
    let src = r#"
pub fn main() -> i64
    var a: [..]i64
    var i: i64 = 0
    while i < 5 do
        a.push(i * 10)
        i += 1
    end
    return a[0] + a[4] + a.len()
end
"#;
    assert_eq!(run_source(src), 45);
}

#[test]
fn arc_external_array_push_in_branch_zero_leaks() {
    let src = r#"
pub fn main() -> i64
    var a: [..]i64
    let cond = true
    if cond then
        a.push(7)
        a.push(9)
    end
    return a.len() + a[1]
end
"#;
    assert_eq!(run_source(src), 11);
}

#[test]
fn arc_escaping_slice_alias_zero_leaks() {
    let src = r#"
pub fn main() -> i64
    let a = [10, 20, 30, 40]
    let s = a[1..3]
    var sum: i64 = 0
    if s.len == 2 then
        sum = s[0] + s[1]
    end
    return sum
end
"#;
    assert_eq!(run_source(src), 50);
}

#[test]
fn side_effecting_receiver_evaluated_once() {
    let src = r#"
ref struct Counter
    calls: i64
end
ref struct Holder
    items: [..]i64
end
fn get_holder(c: Counter, h: Holder) -> Holder
    c.calls += 1
    return h
end
pub fn main() -> i64
    let c = Counter{ calls = 0 }
    let h = Holder{}
    get_holder(c, h).items.push(42)
    get_holder(c, h).items.push(8)
    return c.calls * 100 + h.items[0] + h.items[1]
end
"#;
    assert_eq!(run_source(src), 250);
}

#[test]
fn arc_heap_str_containers_zero_leaks() {
    let src = r#"
ref struct BoxedStr
    label: str
    tags: [..]str
end
pub fn main() -> i64
    let s1 = "heap_string_over_14_bytes_alpha"
    let s2 = "heap_string_over_14_bytes_beta_"
    var arr: [..]str = [s1]
    arr.push(s2)
    let b = BoxedStr{ label = s1 + "_copy" }
    b.tags.push(s2 + "_tag")
    return arr[0].len() + arr[1].len() + b.label.len() + b.tags[0].len()
end
"#;
    assert_eq!(run_source(src), 31 + 31 + 36 + 35);
}

#[test]
fn bounded_memory_10k_heap_str_arc_loop_zero_leaks() {
    let src = r#"
pub fn main() -> i64
    var i: i64 = 0
    var total: i64 = 0
    while i < 10000 do
        let a = "heap_allocated_prefix_"
        let b = f"{a}iter={i:05}_suffix"
        let c = b + "_tail"
        let d = c.slice(0, 20)
        total = total + d.len()
        i = i + 1
    end
    return total
end
"#;
    let out = compile_source("m3_10k_heap_str", src).expect("10k heap str loop should compile");
    let mut vm = Vm::new(&out.module);
    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(200_000));
    assert_eq!(vm.arc_live_count(), 0);
}

#[test]
fn arc_escaping_branch_optional_ref_str_zero_leaks() {
    let src = r#"
ref struct LinkTarget
    url: str
end
fn make_target(cond: bool, tag: i64) -> ?LinkTarget
    if not cond then
        return nil
    end
    return LinkTarget{ url = f"https://example.com/{tag}_long_heap_url" }
end
pub fn main() -> i64
    var url = ""
    if true then
        if make_target(true, 42) |lt| then
            url = lt.url
        end
    end
    return url.len()
end
"#;
    assert_eq!(run_source(src), 36);
}
