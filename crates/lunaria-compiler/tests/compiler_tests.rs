use lunaria_compiler::compile_source;
use lunaria_vm::{LBC_MAGIC, Module, Vm, VmStatus};

fn run_source(src: &str) -> u64 {
    execute_source(src, VmStatus::Ok)
}

fn execute_source(src: &str, status: VmStatus) -> u64 {
    let out = compile_source("test", src).unwrap_or_else(|e| {
        panic!("compilation failed: {}", e.to_json().unwrap_or_default());
    });
    assert_eq!(&out.bytecode[0..4], &LBC_MAGIC.to_be_bytes());
    let decoded = Module::decode(&out.bytecode).expect("valid .lbc decode");
    let mut vm = Vm::new(&decoded);
    assert_eq!(vm.run(0), status);
    assert_eq!(vm.arc_live_count(), 0, "ARC leak detected after execution:\n{src}");
    vm.reg(0).expect("r0 present")
}

#[test]
fn vm_e2e_integer_remainder_and_bitwise() {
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
    for op in ["/", "%"] {
        let src = format!("pub fn main() -> i64\n return -7 {op} 0\nend");
        execute_source(&src, VmStatus::TrapOob);
    }
    let src = "pub fn main() -> i64\n var x = 17\n x %= 5\n return x\nend";
    assert_eq!(run_source(src), 2);
}

#[test]
fn vm_e2e_basic_programs() {
    let cases = [
        (
            65,
            r#"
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
"#,
        ),
        (
            720,
            r#"
fn fact(n: i64) -> i64
    if n <= 1 then
        return 1
    end
    return n * fact(n - 1)
end

pub fn main() -> i64
    return fact(6)
end
"#,
        ),
        (
            111,
            r#"
fn two() -> i64
    return 2
end

pub fn main() -> i64
    var x = 10
    let value = x + (two() do
        x = 99
    end)
    return value + x
end
"#,
        ),
        (
            i64::MIN as u64,
            r#"
pub fn main() -> i64
    var x = 9223372036854775807
    x = x - 128
    x = x + 128
    return x + 1
end
"#,
        ),
        (
            82,
            r#"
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
"#,
        ),
        (
            200004,
            r#"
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
"#,
        ),
        (
            36,
            r#"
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
"#,
        ),
    ];

    for (expected, src) in cases {
        assert_eq!(run_source(src), expected);
    }
}

#[test]
fn negative_capabilities_and_arena_pod_rules() {
    let cases = [
        (
            "no_alloc_direct",
            "E3201",
            r#"
@no_alloc
fn bad_drag_alloc() -> [..]i64
    return [1, 2, 3]
end
"#,
        ),
        (
            "no_alloc_trans",
            "E3201",
            r#"
ref struct Node
    id: i64
end
fn make_node() -> Node
    return Node{ id = 1 }
end
@no_alloc
fn fast_path() -> Node
    return make_node()
end
"#,
        ),
        (
            "arena_arc",
            "E3101",
            r#"
@arena
struct BadArenaNode
    items: [..]i64
end
"#,
        ),
        (
            "arena_escape",
            "E3102",
            r#"
@arena
struct TempNode
    id: u64
end
ref struct PersistentHolder
    leaked: TempNode
end
"#,
        ),
        (
            "arena_alloc_ref",
            "E3103",
            r#"
ref struct HeapObj
    v: i64
end
fn bad()
    let o = HeapObj{ v = 1 }
    let _ = arena_alloc(o)
end
"#,
        ),
        (
            "ro_mut",
            "E3202",
            r#"
@transactional
fn commit_counter(current: i64, delta: i64) -> i64
    return current + delta
end
@readonly_append
fn bad_idle_mutate() -> i64
    return commit_counter(1, 2)
end
"#,
        ),
        (
            "sandbox_io",
            "E3203",
            r#"
import std.fs
fn helper() -> str
    return fs.read_text("secret.txt")
end
@sandbox
fn untrusted() -> str
    return helper()
end
"#,
        ),
    ];

    for (name, expected_code, src) in cases {
        let err = compile_source(name, src).expect_err(name);
        assert!(
            err.diagnostics.items.iter().any(|d| d.code == expected_code),
            "{name}: expected {expected_code}, got {:?}",
            err.diagnostics.items
        );
        if expected_code == "E3203" {
            let json = err.to_json().expect("json serialization");
            assert!(json.contains("\"code\":\"E3203\""));
            assert!(json.contains("\"file\":\"<memory>\""));
        }
    }
}

#[test]
fn vm_e2e_bounded_memory_arc_loop() {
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
    let out = compile_source("arc_bounded_loop", src).expect("should compile");
    let mut vm = Vm::new(&out.module);
    let res = vm.run(0);
    // sum_{i=0}^{1999} 2*i = 2 * (1999 * 2000 / 2) = 3_998_000
    assert_eq!(res, VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(3_998_000));
    assert_eq!(vm.arc_live_count(), 0, "all temporary ARC objects must be released");
}

#[test]
fn vm_e2e_struct_field_assignment_and_aliases() {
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
arena struct Draw
    p: Pair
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
    var d = Draw{ p = Pair{ x = 3, y = 7 } }
    d.p.x -= 1
    return copy.p.y * 10000 + a.p.y * 1000 + a.tag * 100 + b.p.x * 10 + b.value + d.p.x
end
"#;
    assert_eq!(run_source(src), 24565);
}

#[test]
fn invalid_assignment_target_is_a_compile_error() {
    let src = "pub fn main() -> i64\n (1 + 2) = 4\n return 0\nend";
    let error = compile_source("assignment", src).expect_err("invalid target");
    assert!(error.to_json().unwrap().contains("unsupported assignment target"));
}

#[test]
fn vm_e2e_source_arena_alloc() {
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

    let mut vm = Vm::with_config(
        &module,
        lunaria_vm::VmConfig {
            arena_capacity: 24,
            arena_max_bytes: 24,
            ..Default::default()
        },
    );
    assert_eq!(vm.run(0), VmStatus::TrapOom);
    assert_eq!(vm.frame_arena().used(), 24);
}

#[test]
fn vm_e2e_in_place_quicksort() {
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
fn vm_e2e_struct_array_and_slice_aliasing() {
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
fn vm_e2e_array_scalar_element_types_and_empty_arrays() {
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
fn vm_e2e_collection_bounds_errors() {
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
    for statement in ["let _ = a[false]", "a[0] = [3]", "let _ = [1, false]", "a[..] = a[..]"] {
        let src = format!("pub fn main() -> i64\n var a = [4, 7]\n {statement}\n return 0\nend");
        assert!(compile_source("bad collection operation", &src).is_err(), "{statement}");
    }
}

#[test]
fn vm_e2e_order_pipeline() {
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
fn vm_e2e_unsigned_integer_edges() {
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
    for op in ["/", "%"] {
        let src = format!("pub fn main() -> u64\n let x: u64 = 1 << 63\n return x {op} 0\nend");
        execute_source(&src, VmStatus::TrapOob);
    }
}

#[test]
fn vm_e2e_push_initializes_collection_places() {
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
fn collection_defaults_and_nested_arena_payloads_are_checked() {
    for (code, src) in [
        ("E3201", "@no_alloc\npub fn main() -> i64\n var a: [..]i64\n return a.len\nend"),
        ("E3101", "struct Box\n a: [..]i64\nend\narena struct Draw\n box: Box\nend"),
        ("E3101", "arena struct Draw\n view: []i64\nend"),
        (
            "E3102",
            "arena struct Draw\n n: i64\nend\nstruct Box\n a: Draw\nend\nref struct Persistent\n box: Box\nend",
        ),
        (
            "E3103",
            "struct Box\n a: [..]i64\nend\npub fn main()\n let _ = arena_alloc(Box{ a = [1] })\nend",
        ),
        ("E3105", "struct Box\n next: ?Box\nend"),
    ] {
        let err = compile_source("allocation rules", src).expect_err("invalid allocation rules");
        assert!(err.to_json().unwrap().contains(code), "{err:?}");
    }
}

#[test]
fn vm_e2e_value_struct_binary_heap() {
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
fn p0_hardening_strict_diagnostics_and_limits() {
    // 1. Unresolved identifier error
    let err = compile_source("unresolved_ident", "pub fn main() -> i64\n    return nope\nend\n")
        .expect_err("unresolved identifier must fail");
    assert!(
        err.diagnostics.items.iter().any(|d| d.code == "E3011" && d.message.contains("nope")),
        "expected E3011 for unresolved ident, got {:?}",
        err.diagnostics.items
    );

    // 2. Unresolved field error
    let err = compile_source(
        "unresolved_field",
        "struct Pt\n    x: i64\nend\npub fn main() -> i64\n    let p = Pt{ x = 1 }\n    return p.missing\nend\n",
    )
    .expect_err("unresolved field must fail");
    assert!(
        err.diagnostics.items.iter().any(|d| d.code == "E3012" && d.message.contains("missing")),
        "expected E3012 for unresolved field, got {:?}",
        err.diagnostics.items
    );

    // 3. Incompatible binary operand types (1 + "a")
    let err = compile_source("bad_binop", "pub fn main() -> i64\n    return 1 + \"a\"\nend\n")
        .expect_err("1 + \"a\" must fail");
    assert!(
        err.diagnostics.items.iter().any(|d| d.code == "E3013"),
        "expected E3013 for 1 + \"a\", got {:?}",
        err.diagnostics.items
    );

    // 4. Struct exceeding 255 slots rejected with E4001
    let mut big_fields = String::new();
    for i in 0..260 {
        big_fields.push_str(&format!("    f{i}: i64\n"));
    }
    let big_src =
        format!("struct Huge\n{big_fields}end\npub fn main() -> i64\n    return 0\nend\n");
    let err = compile_source("huge_struct", &big_src).expect_err(">255-slot struct must fail");
    assert!(
        err.diagnostics.items.iter().any(|d| d.code == "E4001" && d.message.contains("255")),
        "expected E4001 for >255-slot struct, got {:?}",
        err.diagnostics.items
    );

    // 5. >512 expression nesting depth rejected with E1063
    let nested = format!("{}1{}", "(".repeat(520), ")".repeat(520));
    let nest_src = format!("pub fn main() -> i64\n    return {nested}\nend\n");
    let err = compile_source("deep_nesting", &nest_src).expect_err(">512 nesting must fail");
    assert!(
        err.diagnostics.items.iter().any(|d| d.code == "E1063"),
        "expected E1063 for >512 nesting, got {:?}",
        err.diagnostics.items
    );
}

#[test]
fn multi_file_imports_transitive_isolation_missing_and_cycles() {
    let base = std::env::temp_dir().join(format!("lunaria_p1_m1_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("sub")).unwrap();

    // 1. Transitive relative imports (main -> sub/mid -> sub/leaf) + duplicate-name isolation (mod_a & mod_b)
    std::fs::write(base.join("sub/leaf.luna"), "pub fn bonus() -> i64\n    return 7\nend\n")
        .unwrap();
    std::fs::write(
        base.join("sub/mid.luna"),
        "import leaf\npub fn compute(x: i64) -> i64\n    return x * 2 + leaf.bonus()\nend\n",
    )
    .unwrap();
    std::fs::write(
        base.join("mod_a.luna"),
        "pub struct Item\n    v: i64\nend\npub fn calc(x: i64) -> i64\n    let it = Item{ v = x + 10 }\n    return it.v\nend\n",
    )
    .unwrap();
    std::fs::write(
        base.join("mod_b.luna"),
        "pub struct Item\n    v: i64\nend\npub fn calc(x: i64) -> i64\n    let it = Item{ v = x * 100 }\n    return it.v\nend\n",
    )
    .unwrap();
    std::fs::write(
        base.join("main.luna"),
        "import sub.mid\nimport mod_a\nimport mod_b\npub fn main() -> i64\n    return mid.compute(5) + mod_a.calc(3) + mod_b.calc(4)\nend\n",
    )
    .unwrap();

    let out = lunaria_compiler::compile_file(&base.join("main.luna")).expect("compile multi-file");
    let mut vm = Vm::new(&out.module);
    assert_eq!(vm.run(0), VmStatus::Ok);
    // mid.compute(5) = 17, mod_a.calc(3) = 13, mod_b.calc(4) = 400 -> 430
    assert_eq!(vm.reg(0), Some(430));

    // 2. Missing module error (E2001)
    std::fs::write(
        base.join("missing.luna"),
        "import does_not_exist\npub fn main() -> i64\n    return 0\nend\n",
    )
    .unwrap();
    let err = lunaria_compiler::compile_file(&base.join("missing.luna"))
        .expect_err("missing import must fail");
    assert!(
        err.diagnostics.items.iter().any(|d| d.code == "E2001"),
        "expected E2001, got {:?}",
        err.diagnostics.items
    );

    // 3. Cyclic import detection (E2002)
    std::fs::write(
        base.join("cyc_a.luna"),
        "import cyc_b\npub fn main() -> i64\n    return cyc_b.f()\nend\n",
    )
    .unwrap();
    std::fs::write(base.join("cyc_b.luna"), "import cyc_a\npub fn f() -> i64\n    return 1\nend\n")
        .unwrap();
    let err = lunaria_compiler::compile_file(&base.join("cyc_a.luna"))
        .expect_err("cyclic import must fail");
    assert!(
        err.diagnostics.items.iter().any(|d| d.code == "E2002"),
        "expected E2002, got {:?}",
        err.diagnostics.items
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn p0_arc_early_exit_loop_zero_leaks() {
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
fn p0_arc_external_array_push_in_loop_and_branch() {
    // Previously UAF + double-free when pushing to an uninitialized/nil array inside a loop or branch.
    let loop_src = r#"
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
    assert_eq!(run_source(loop_src), 45);

    let branch_src = r#"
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
    assert_eq!(run_source(branch_src), 11);
}

#[test]
fn p0_arc_escaping_slice_alias_and_single_eval_receiver() {
    // Alias/slice escaping across a branch/loop must not UAF the backing array.
    let slice_src = r#"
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
    assert_eq!(run_source(slice_src), 50);

    // Side-effecting receiver `get_holder().items.push(x)` must evaluate `get_holder()` strictly once.
    let receiver_src = r#"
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
    assert_eq!(run_source(receiver_src), 250);
}

#[test]
fn p1_arc_heap_str_containers_zero_leaks() {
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
fn p0_opt_bce_licm_sroa_edge_cases() {
    let bce_empty_src = r#"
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
    assert_eq!(run_source(bce_empty_src), 0);
    execute_source(
        "pub fn main() -> i64\n let a = [10, 20, 30]\n let idx = -1\n return a[idx]\nend\n",
        VmStatus::TrapOob,
    );

    let licm_alias_src = r#"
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
    assert_eq!(run_source(licm_alias_src), 91);

    let sroa_loop_src = r#"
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
    assert_eq!(run_source(sroa_loop_src), 1127);
}

#[test]
fn p1_const_reassign_field_mutation_and_shadowing() {
    for (name, src) in [
        ("const_reassign", "pub fn main() -> i64\n const X: i64 = 10\n X = 20\n return X\nend\n"),
        (
            "const_field_mutate",
            "struct Pt\n x: i64\nend\npub fn main() -> i64\n const p = Pt{ x = 1 }\n p.x = 2\n return p.x\nend\n",
        ),
    ] {
        let err = compile_source(name, src).expect_err(name);
        assert!(
            err.diagnostics.items.iter().any(|d| d.code == "E3005"),
            "{name}: expected E3005, got {:?}",
            err.diagnostics.items
        );
    }

    // Inner `var X` cleanly shadows outer/module `const X`.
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
fn p1_visibility_and_diamond_imports() {
    let vis_dir = std::env::temp_dir().join("lunaria_p1_vis_matrix");
    let _ = std::fs::remove_dir_all(&vis_dir);
    std::fs::create_dir_all(&vis_dir).unwrap();
    std::fs::write(
        vis_dir.join("libm.luna"),
        "pub struct PubBox\n pub open: i64\n secret: i64\nend\nenum PrivEnum\n A\nend\nfn priv_fn() -> i64\n return 9\nend\n",
    )
    .unwrap();
    for (fname, body) in [
        ("bad_fn.luna", "import libm\npub fn main() -> i64\n return libm.priv_fn()\nend\n"),
        (
            "bad_field.luna",
            "import libm\npub fn main() -> i64\n let b = libm.PubBox{ open = 1, secret = 2 }\n return b.secret\nend\n",
        ),
        ("bad_enum.luna", "import libm\npub fn main(e: libm.PrivEnum) -> i64\n return 0\nend\n"),
    ] {
        std::fs::write(vis_dir.join(fname), body).unwrap();
        let err = lunaria_compiler::compile_file(&vis_dir.join(fname)).expect_err(fname);
        assert!(err.diagnostics.items.iter().any(|d| d.code == "E3004"), "{fname}: {err:?}");
    }
    let _ = std::fs::remove_dir_all(&vis_dir);

    let dia_dir = std::env::temp_dir().join("lunaria_p1_diamond");
    let _ = std::fs::remove_dir_all(&dia_dir);
    std::fs::create_dir_all(&dia_dir).unwrap();
    std::fs::write(dia_dir.join("d.luna"), "pub fn base() -> i64\n return 100\nend\n").unwrap();
    std::fs::write(
        dia_dir.join("b.luna"),
        "import d\nfn helper() -> i64\n return 7\nend\npub fn compute() -> i64\n return d.base() + helper()\nend\n",
    )
    .unwrap();
    std::fs::write(
        dia_dir.join("c.luna"),
        "import d\nfn helper() -> i64\n return 13\nend\npub fn compute() -> i64\n return d.base() + helper()\nend\n",
    )
    .unwrap();
    std::fs::write(
        dia_dir.join("a.luna"),
        "import b\nimport c\npub fn main() -> i64\n return b.compute() + c.compute()\nend\n",
    )
    .unwrap();
    let dia_out = lunaria_compiler::compile_file(&dia_dir.join("a.luna")).expect("diamond compile");
    let mut dvm = Vm::new(&dia_out.module);
    assert_eq!(dvm.run(0), VmStatus::Ok);
    assert_eq!(dvm.reg(0), Some(220));
    assert_eq!(dvm.arc_live_count(), 0);
    let _ = std::fs::remove_dir_all(&dia_dir);
}

#[test]
fn p1_illegal_casts_and_host_fn_errors() {
    for (name, src) in [
        ("str_to_i64", "pub fn main() -> i64\n return \"hi\" as i64\nend\n"),
        (
            "struct_to_i64",
            "struct S\n x: i64\nend\npub fn main() -> i64\n return S{ x = 1 } as i64\nend\n",
        ),
        ("i64_to_str", "pub fn main() -> str\n return 1 as str\nend\n"),
    ] {
        assert!(compile_source(name, src).is_err(), "{name} cast should be rejected");
    }
    let _ = run_source(
        "pub fn main() -> i64\n let z = 0.0\n let nan = z / z\n return nan as i64\nend\n",
    );

    let bad_param = "struct Pair\n a: i64\n b: i64\nend\n@host\nfn take_pair(p: Pair) -> i64\n return 0\nend\npub fn main() -> i64\n return 0\nend\n";
    let err = compile_source("bad_host_param", bad_param).expect_err("bad host param");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E3015"));

    let bad_arity = "@host\nfn ping(x: i64) -> i64\n return 0\nend\npub fn main() -> i64\n return ping(1, 2)\nend\n";
    let err = compile_source("bad_host_arity", bad_arity).expect_err("bad host arity");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E3002"));
}

#[test]
fn m3_str_len_concat_slice_and_fstring_formatting() {
    let src = r#"
struct Pt
    x: i64
    y: i64
end

fn double(n: i64) -> i64
    return n * 2
end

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

    -- Plain strings remain strictly literal
    let plain = "{a} + {b}"
    if plain != "{a} + {b}" then return 6 end

    -- Inline arithmetic, field access, function calls, escaped braces
    let p = Pt { x = 10, y = 20 }
    let s1 = f"sum={p.x + p.y}, dbl={double(7)}, braces={{ok}}"
    if s1 != "sum=30, dbl=14, braces={ok}" then return 7 end

    -- Format specifiers: width, fill/align, zero-pad, float precision, int bases, alternate
    let s2 = f"{42:05}|{-7:04}|{255:x}|{255:#X}|{10:#b}|{63:#o}"
    if s2 != "00042|-007|ff|0XFF|0b1010|0o77" then return 8 end

    let pi = 3.1415926
    let s3 = f"{pi:.2}|{"hi":>5}|{"hi":*<5}|{"hi":_^6}|{true}"
    if s3 != "3.14|   hi|hi***|__hi__|true" then return 9 end

    return 42
end
"#;
    let out = lunaria_compiler::compile_source("m3_str_fstring", src)
        .expect("m3 str & fstring should compile");
    let mut vm = Vm::new(&out.module);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(42));
    assert_eq!(vm.arc_live_count(), 0, "all >14B LunaStrs must be reclaimed on return");
}

#[test]
fn m3_fstring_compile_time_spec_validation_rejects_invalid() {
    let cases = [
        // precision on str
        "pub fn main() -> str\n    let s = \"hi\"\n    return f\"{s:.2}\"\nend\n",
        // hex base on f64
        "pub fn main() -> str\n    let x = 3.14\n    return f\"{x:x}\"\nend\n",
        // alternate '#' without integer base
        "pub fn main() -> str\n    let n = 42\n    return f\"{n:#}\"\nend\n",
        // zero-pad on str
        "pub fn main() -> str\n    let s = \"hi\"\n    return f\"{s:05}\"\nend\n",
        // unformattable struct type
        "struct Pt\n    x: i64\nend\npub fn main() -> str\n    let p = Pt { x = 1 }\n    return f\"{p}\"\nend\n",
    ];
    for (idx, src) in cases.iter().enumerate() {
        let err = lunaria_compiler::compile_source("m3_invalid_spec", src)
            .expect_err(&format!("case {idx} must be rejected at compile time"));
        assert!(
            err.diagnostics.items.iter().any(|d| d.code == "E3014"),
            "case {idx} expected E3014, got: {:?}",
            err.diagnostics.items
        );
    }
}

#[test]
fn m3_bounded_memory_10k_heap_str_arc_loop() {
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
    let out = lunaria_compiler::compile_source("m3_10k_heap_str", src)
        .expect("10k heap str loop should compile");
    let mut vm = Vm::new(&out.module);
    vm.set_fuel(u64::MAX);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(200_000));
    assert_eq!(
        vm.arc_live_count(),
        0,
        "10,000-iteration >14B LunaStr loop must reclaim all heap strings"
    );
}

#[test]
fn milestone1_casts_const_and_visibility() {
    // 1. Numeric casts (i64 <-> f64, i32 sign-ext, u8 mask, f32 rounding, bool)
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
    let out = compile_source("cast_test.luna", cast_src).expect("casts compile");
    let mut vm = Vm::new(&out.module);
    assert_eq!(vm.run(0), VmStatus::Ok);
    // 42 + 1 + (-1) + 1 = 43
    assert_eq!(vm.reg(0), Some(43));

    // 2. Top-level pub const + cross-module visibility + unknown alias.MissingType -> E3001
    let base = std::env::temp_dir().join("lunaria_m1_vis_test");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(
        base.join("defs.luna"),
        r#"
pub const BASE: i64 = 100
const SECRET: i64 = 7
pub struct Boxed
    pub val: i64
    hidden: i64
end
struct PrivateStruct
    pub x: i64
end
"#,
    )
    .unwrap();
    std::fs::write(
        base.join("ok_main.luna"),
        r#"
import defs
const LOCAL: i64 = 23
pub fn main() -> i64
    return defs.BASE + LOCAL
end
"#,
    )
    .unwrap();
    let out = lunaria_compiler::compile_file(&base.join("ok_main.luna")).expect("pub const works");
    let mut vm = Vm::new(&out.module);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(123));

    // Private const, private struct, and unknown alias.MissingType must fail
    std::fs::write(
        base.join("bad_priv_const.luna"),
        "import defs\npub fn main() -> i64\n    return defs.SECRET\nend\n",
    )
    .unwrap();
    let err = lunaria_compiler::compile_file(&base.join("bad_priv_const.luna"))
        .expect_err("private const must fail");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E3004"));

    std::fs::write(
        base.join("bad_priv_struct.luna"),
        "import defs\npub fn main(p: defs.PrivateStruct) -> i64\n    return p.x\nend\n",
    )
    .unwrap();
    let err = lunaria_compiler::compile_file(&base.join("bad_priv_struct.luna"))
        .expect_err("private struct must fail");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E3004"));

    std::fs::write(
        base.join("bad_missing_type.luna"),
        "import defs\npub fn main(p: defs.DoesNotExist) -> i64\n    return 0\nend\n",
    )
    .unwrap();
    let err = lunaria_compiler::compile_file(&base.join("bad_missing_type.luna"))
        .expect_err("unknown alias.MissingType must fail");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E3001"));

    let _ = std::fs::remove_dir_all(&base);
}
