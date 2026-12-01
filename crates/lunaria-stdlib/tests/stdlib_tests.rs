use lunaria_stdlib::{math::*, runtime::*, vfs::*};
use lunaria_vm::VmStatus;

macro_rules! check_eq {
    ($($a:expr => $b:expr),* $(,)?) => { $(assert_eq!($a, $b);)* };
}

#[test]
fn math_vectors_rect_mat4_and_spring() {
    let a = Vec2::new(3.0, 4.0);
    assert!((a.length() - 5.0).abs() < 1e-6 && (a.normalize().length() - 1.0).abs() < 1e-6);
    let (r1, r2) = (Rect::new(10.0, 20.0, 100.0, 50.0), Rect::new(80.0, 40.0, 40.0, 40.0));
    let m = Mat4::translation(10.0, 20.0, 0.0) * Mat4::scale(2.0, 3.0, 1.0);
    check_eq!(
        Vec2::ZERO.lerp(Vec2::new(10.0, 20.0), 0.5) => Vec2::new(5.0, 10.0),
        Vec3::new(1.0, 0.0, 0.0).cross(Vec3::new(0.0, 1.0, 0.0)) => Vec3::new(0.0, 0.0, 1.0),
        Vec4::new(1.0, 2.0, 3.0, 4.0).dot(Vec4::ONE) => 10.0,
        r1.center() => Vec2::new(60.0, 45.0),
        r1.union(r2) => Rect::new(10.0, 20.0, 110.0, 60.0),
        r1.inset(5.0) => Rect::new(15.0, 25.0, 90.0, 40.0),
        m.transform_point2(Vec2::new(4.0, 5.0)) => Vec2::new(18.0, 35.0),
        Mat4::IDENTITY.transpose() => Mat4::IDENTITY,
    );
    assert!(
        r1.contains(Vec2::new(50.0, 40.0))
            && !r1.contains(Vec2::new(200.0, 40.0))
            && r1.intersects(r2)
    );

    let mut spring = Spring2D::new(Vec2::ZERO);
    spring.set_target(Vec2::new(100.0, -50.0));
    assert!(!spring.is_settled());
    for _ in 0..240 {
        spring.step(1.0 / 60.0);
    }
    assert!(spring.is_settled() && spring.position == Vec2::new(100.0, -50.0));
}

#[test]
fn vfs_memory_and_local_backend() {
    let mut mem = MemoryVfs::new();
    mem.insert("notes/a.txt", b"hello".to_vec());
    assert!(mem.exists("notes/a.txt"));
    assert_eq!(mem.read("notes/a.txt").unwrap(), b"hello");
    assert_eq!(mem.list("notes/"), vec!["notes/a.txt".to_owned()]);
    assert!(matches!(mem.read("notes/missing.txt"), Err(VfsError::NotFound(_))));
    assert_eq!(mem.remove("notes/a.txt"), Some(b"hello".to_vec()));
    assert!(!mem.exists("notes/a.txt"));

    let tmp = std::env::temp_dir().join("lunaria_stdlib_vfs_test");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let local = LocalFsVfs::new(&tmp);
    assert!(local.write("../escape.txt", b"no").is_err());
    assert!(local.write("/abs.txt", b"no").is_err());
    local.write("sub/ok.txt", b"world").unwrap();
    assert!(local.exists("sub/ok.txt"));
    assert_eq!(local.read("sub/ok.txt").unwrap(), b"world");
    let _ = std::fs::remove_dir_all(&tmp);
}

struct RealCompiler;

impl ModuleCompiler for RealCompiler {
    fn compile(&self, source: &str, _caps: &Capabilities) -> Result<Vec<u8>, CompileError> {
        lunaria_compiler::compile_source("stdlib_test.luna", source)
            .map(|out| out.bytecode)
            .map_err(|err| CompileError {
                diagnostics: err
                    .diagnostics
                    .items
                    .into_iter()
                    .map(|d| CompileDiagnostic {
                        line: d.line,
                        column: d.column,
                        code: d.code,
                        message: d.message,
                    })
                    .collect(),
            })
    }
}

#[test]
fn runtime_hot_reload_and_diagnostics() {
    let mut rt = HotReloadRuntime::new(RealCompiler);
    let caps = Capabilities {
        max_fuel: 1000,
        max_heap_bytes: 16 * 1024 * 1024,
        guards: vec![Capability::NoAlloc],
    };
    let v1 = "pub fn main() -> i64\n    return 42\nend\n";
    let v2 = "pub fn main() -> i64\n    return 77\nend\n";
    let info1 = rt.compile_module("lens_a", v1, caps.clone()).expect("v1 compile");
    let res1 = rt.execute("lens_a", 0).expect("v1 execute");
    let info2 = rt.compile_module("lens_a", v2, caps.clone()).expect("v2 compile");
    check_eq!(
        (info1.generation, res1.status, res1.r0) => (1, VmStatus::Ok, Some(42)),
        (info2.generation, rt.execute("lens_a", 0).unwrap().r0) => (2, Some(77)),
    );
    let bad = "pub fn main() -> i64\n    return missing_var\nend\n";
    match rt.compile_module("bad", bad, caps).unwrap_err() {
        RuntimeError::Compile(ce) => assert!(
            ce.diagnostics.iter().any(|d| d.code == "E3011"),
            "expected E3011, got {:?}",
            ce.diagnostics
        ),
        other => panic!("expected compile error, got {other:?}"),
    }
    assert!(rt.unload("lens_a") && rt.generation("lens_a").is_none());
}

#[test]
fn stdlib_host_math_io_and_hot_reload_execution() {
    use lunaria_stdlib::register_stdlib_with_writer;
    use lunaria_vm::{HostRegistry, Instruction, Module, Opcode, Vm};
    use std::sync::{Arc, Mutex};

    let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut reg = HostRegistry::new();
    register_stdlib_with_writer(&mut reg, buf.clone());

    let module = Module::new(
        vec![],
        vec![9.0_f64.to_bits(), 2.0_f64.to_bits(), 3.0_f64.to_bits()],
        vec![
            Instruction::ad(Opcode::LoadConst, 0, 0),
            Instruction::ad(Opcode::CallHost, 0, 0), // r0 = sqrt(9.0) = 3.0
            Instruction::ad(Opcode::LoadConst, 1, 1),
            Instruction::ad(Opcode::LoadConst, 2, 2),
            Instruction::ad(Opcode::CallHost, 1, 1), // r1 = pow(2.0, 3.0) = 8.0
            Instruction::abc(Opcode::AddF64, 0, 0, 1),
            Instruction::ad_signed(Opcode::LoadImm, 3, 42),
            Instruction::ad(Opcode::CallHost, 3, 2), // __println_i64(42)
            Instruction::abc(Opcode::Halt, 0, 0, 0),
        ],
    )
    .with_host_imports(vec![
        "std.math.sqrt".to_owned(),
        "std.math.pow".to_owned(),
        "std.io.__println_i64".to_owned(),
    ]);

    let mut vm = Vm::new(&module);
    vm.bind_hosts(&reg).expect("bind stdlib");
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert!((f64::from_bits(vm.reg(0).unwrap()) - 11.0).abs() < 1e-12);
    assert_eq!(String::from_utf8(buf.lock().unwrap().clone()).unwrap(), "42\n");

    let mut rt = HotReloadRuntime::with_stdlib(RealCompiler);
    rt.register_host_fn("custom_ping", |call| call.ret_i64(7));
    let src = "@host\nfn custom_ping() -> i64\n    return 0\nend\npub fn main() -> i64\n    return custom_ping() + 2\nend\n";
    rt.compile_module("m", src, Capabilities::default()).expect("compile");
    let res = rt.execute("m", 0).expect("execute");
    assert_eq!((res.status, res.r0), (VmStatus::Ok, Some(9)));
}
