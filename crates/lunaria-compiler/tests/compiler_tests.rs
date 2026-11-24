use std::path::Path;

use lunaria_compiler::{RegAllocator, compile_file, compile_source};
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
            12,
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
fn vm_e2e_cross_file_fixture_07() {
    let fixture_entry =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/07_cross_file/main.luna");
    let mut diags = lunaria_compiler::CompilerDiagnostics::new();
    let graph = lunaria_compiler::ModuleResolver::resolve_file(&fixture_entry, &mut diags)
        .expect("resolve 07_cross_file");
    assert_eq!(graph.modules.len(), 3);

    let tmp = std::env::temp_dir().join("lunaria_compiler_test_07_cross_file");
    let _ = std::fs::create_dir_all(&tmp);
    let files = [
        (
            "math_utils.luna",
            r#"
pub fn clamp_f32(val: f32, lo: f32, hi: f32) -> f32
    if val < lo then
        return lo
    end
    if val > hi then
        return hi
    end
    return val
end

pub fn lerp_f32(a: f32, b: f32, t: f32) -> f32
    let clamped = clamp_f32(t, 0.0, 1.0)
    return a + (b - a) * clamped
end

fn square(x: f32) -> f32
    return x * x
end

pub fn dist_sq(x1: f32, y1: f32, x2: f32, y2: f32) -> f32
    return square(x2 - x1) + square(y2 - y1)
end
"#,
        ),
        (
            "models.luna",
            r#"
import math_utils

pub struct Point2D
    x: f32
    y: f32
end

pub ref struct Particle
    id: u64
    pos: Point2D
    energy: f32
end

pub fn make_particle(id: u64, x: f32, y: f32) -> Particle
    return Particle{
        id = id,
        pos = Point2D{ x = x, y = y },
        energy = 1.0,
    }
end

pub fn move_toward(p: Particle, target: Point2D, t: f32) -> Point2D
    return Point2D{
        x = math_utils.lerp_f32(p.pos.x, target.x, t),
        y = math_utils.lerp_f32(p.pos.y, target.y, t),
    }
end
"#,
        ),
        (
            "main.luna",
            r#"
import math_utils
import models

pub fn main() -> i64
    let p = models.make_particle(1, 0.0, 0.0)
    let target = models.Point2D{ x = 10.0, y = 20.0 }

    let mid = models.move_toward(p, target, 0.5)
    let d2 = math_utils.dist_sq(mid.x, mid.y, target.x, target.y)

    if d2 == 125.0 then
        return 125
    end
    return 0
end
"#,
        ),
    ];
    for (name, src) in files {
        std::fs::write(tmp.join(name), src).expect(name);
    }

    let out = compile_file(&tmp.join("main.luna")).unwrap_or_else(|e| {
        panic!("07_cross_file compile failed: {}", e.to_json().unwrap_or_default());
    });
    let _ = std::fs::remove_dir_all(&tmp);

    assert_eq!(out.graph.modules.len(), 3);
    assert_eq!(&out.bytecode[0..4], b"LUNA");

    let decoded = Module::decode(&out.bytecode).expect("valid .lbc");
    let mut vm = Vm::new(&decoded);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.reg(0), Some(125));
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
    return fs.read_file("secret.txt")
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
fn regalloc_scopes_and_max_stack_size() {
    let mut ra = RegAllocator::new();
    let r0 = ra.alloc_local("a", 1).unwrap();
    assert_eq!(r0, 0);
    let scope = ra.enter_scope();
    let r1 = ra.alloc_local("b", 2).unwrap();
    assert_eq!(r1, 1);
    let t = ra.alloc_temp().unwrap();
    assert_eq!(t, 3);
    assert_eq!(ra.reg_top(), 4);
    assert_eq!(ra.max_stack_size(), 4);

    ra.free_local_regs(scope);
    assert_eq!(ra.reg_top(), 1);
    assert_eq!(ra.max_stack_size(), 4);
    assert_eq!(ra.lookup_local("a"), Some(0));
    assert_eq!(ra.lookup_local("b"), None);
}

#[test]
fn arc_lowering_emits_cursor_and_sink_ops() {
    let src = r#"
ref struct Boxed
    v: i64
end

fn consume(b: Boxed) -> i64
    return b.v
end

pub fn main() -> i64
    let a = Boxed{ v = 42 }
    let c = a
    let _ = c.v
    return consume(a)
end
"#;
    let out = compile_source("arc_test", src).expect("should compile");
    let main_arc = out.arc_results.iter().find(|r| r.cfg.name == "main").expect("main arc result");
    assert!(main_arc.plan.stats.cursor_borrows >= 1);
    assert!(main_arc.plan.stats.sinks >= 1);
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
    let error = compile_source("assignment", src).err().expect("invalid target");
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
            ..Default::default()
        },
    );
    assert_eq!(vm.run(0), VmStatus::TrapOom);
    assert_eq!(vm.frame_arena().used(), 24);
}
