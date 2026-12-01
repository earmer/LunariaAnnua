use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lunaria_cli::*;
use lunaria_compiler::compile_source;
use lunaria_stdlib::runtime::Capabilities;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn default_run(input: PathBuf) -> RunReport {
    let report = run_file(&RunOptions {
        input,
        entry: None,
        fuel: None,
        json: false,
    })
    .unwrap_or_else(|e| panic!("run failed: {e}"));
    assert_eq!(report.status, "OK", "run status");
    report
}

fn run_lunac(args: &[&str], expect_ok: bool) -> serde_json::Value {
    let out = Command::new(env!("CARGO_BIN_EXE_lunac")).args(args).output().expect("spawn lunac");
    assert!(
        out.status.success() == expect_ok,
        "lunac {args:?} failed (stderr: {})",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(if expect_ok {
        &out.stdout
    } else {
        &out.stderr
    })
    .expect("valid JSON")
}

#[test]
fn e2e_basics_and_collections_fixtures() {
    for (fixture, expected) in [("01_basics.luna", 207), ("03_collections_and_slices.luna", 513)] {
        assert_eq!(default_run(fixtures_dir().join(fixture)).result, expected, "{fixture}");
    }
}

#[test]
fn e2e_unsupported_fixture_constructs_are_compile_errors() {
    for (fixture, code, message) in [
        ("02_structs_and_enums.luna", "E4001", "unsupported match pattern"),
        ("04_errors_and_optionals.luna", "E4001", "unsupported call to `err`"),
        ("05_closures_and_arc.luna", "E4001", "unsupported expression Closure"),
        ("06_declarative_ui_and_capabilities.luna", "E2001", "unresolved import `std.ui`"),
    ] {
        let error = lunaria_compiler::compile_file(&fixtures_dir().join(fixture))
            .expect_err("fixture must report unsupported codegen");
        let diagnostics = error.to_json().unwrap();
        assert!(diagnostics.contains(code) && diagnostics.contains(message), "{diagnostics}");
    }
}

#[test]
fn e2e_fixture_06_negative_capability_tests_rejected() {
    let cases = [
        (
            "no_alloc_violation",
            "E3201",
            "@no_alloc\nfn bad_drag_alloc() -> [..]i64\n    return [1, 2, 3]\nend\n",
        ),
        ("arena_holds_arc", "E3101", "@arena\nstruct BadArenaNode\n    items: [..]i64\nend\n"),
        (
            "arena_escape_to_ref",
            "E3102",
            "@arena\nstruct TempNode\n    id: u32\nend\nref struct PersistentHolder\n    leaked: TempNode\nend\n",
        ),
        (
            "readonly_append_mutation",
            "E3202",
            "@transactional\nfn commit_counter(current: i64, delta: i64) -> i64\n    return current + delta\nend\n@readonly_append\nfn bad_idle_mutate() -> i64\n    return commit_counter(1, 2)\nend\n",
        ),
        (
            "sandbox_io_forbidden",
            "E3203",
            "import std.fs\n@sandbox\nfn bad_read() -> str\n    return fs.read_text(\"x.txt\")\nend\n",
        ),
    ];

    for (id, expected_code, snippet) in cases {
        let err = compile_source(&format!("cap_negative_{id}"), snippet)
            .err()
            .unwrap_or_else(|| panic!("expected `{id}` to fail with {expected_code}"));
        assert!(
            err.diagnostics.items.iter().any(|d| d.code == expected_code),
            "`{id}`: expected {expected_code}, got {:?}",
            err.diagnostics.items
        );
    }
}

#[test]
fn e2e_fixture_07_cross_file_build_and_run() {
    let entry = fixtures_dir().join("07_cross_file/main.luna");
    let out_lbc = std::env::temp_dir().join("lunaria_cli_e2e_07_cross_file.lbc");

    let build = build_file(&BuildOptions {
        input: entry.clone(),
        output: Some(out_lbc.clone()),
        strip: false,
        json: false,
    })
    .expect("build 07_cross_file");
    assert!(build.status == "ok" && build.bytecode_bytes > 16);

    for input in [entry, out_lbc.clone()] {
        assert_eq!(default_run(input).result, 125);
    }
    let _ = fs::remove_file(&out_lbc);
}

#[test]
fn cli_binary_build_run_json_and_errors() {
    let fixture = fixtures_dir().join("07_cross_file/main.luna");
    let out_lbc = std::env::temp_dir().join("lunaria_cli_bin_test.lbc");
    let bad_src = std::env::temp_dir().join("lunaria_cli_bad_syntax.luna");
    fs::write(&bad_src, "fn broken( {\n").expect("write bad source");
    let (fix, lbc, bad) =
        (fixture.to_str().unwrap(), out_lbc.to_str().unwrap(), bad_src.to_str().unwrap());

    assert_eq!(run_lunac(&["build", fix, "-o", lbc, "--json"], true)["status"], "ok");

    let run_json = run_lunac(&["run", lbc, "--fuel", "50000", "--json"], true);
    assert_eq!(run_json["status"], "OK");
    assert_eq!(run_json["result"], 125);

    assert_eq!(run_lunac(&["run", lbc, "--fuel", "1", "--json"], false)["status"], "TRAP_FUEL");

    let err_json = run_lunac(&["build", bad, "--json"], false);
    assert!(err_json["items"].as_array().is_some_and(|items| !items.is_empty()), "got: {err_json}");

    let _ = fs::remove_file(&out_lbc);
    let _ = fs::remove_file(&bad_src);
}

#[test]
fn cli_hot_reload_runtime() {
    let mut rt = new_hot_reload_runtime();
    let info = rt
        .compile_module(
            "demo",
            "pub fn main() -> i64\n    return 42\nend\n",
            Capabilities::default(),
        )
        .expect("hot reload");
    assert_eq!(info.generation, 1);
    let res = rt.execute("demo", 0).expect("run hot reloaded");
    assert_eq!((res.status, res.r0), (lunaria_vm::VmStatus::Ok, Some(42)));
}

#[test]
fn e2e_stdlib_math_io_and_custom_host_callbacks() {
    use lunaria_stdlib::runtime::RuntimeError;
    use std::sync::{Arc, Mutex};

    let src = r#"
import std.math
import std.io

@host
fn add_bonus(x: f64, y: f64) -> i64
    return 0
end

pub fn main() -> i64
    let r = math.sqrt(81.0) + math.pow(2.0, 3.0)
    io.print(42)
    io.println(r)
    io.println(true)
    io.println("ok")
    io.println()
    return add_bonus(r, 25.0)
end
"#;
    let buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let mut rt = lunaria_stdlib::runtime::HotReloadRuntime::new(lunaria_cli::LunariaCompiler);
    lunaria_stdlib::register_stdlib_with_writer(rt.hosts_mut(), buf.clone());
    rt.register_host_fn("add_bonus", |call| {
        let a = call.arg_f64(0)?;
        let b = call.arg_f64(1)?;
        call.ret_i64((a + b) as i64)
    });
    let info = rt.compile_module("host_demo", src, Capabilities::default()).expect("compile host");
    assert_eq!(info.generation, 1);
    let res = rt.execute("host_demo", 0).expect("execute host");
    // sqrt(81.0) = 9.0, pow(2.0, 3.0) = 8.0 -> r = 17 -> add_bonus(17, 25) = 42
    assert_eq!((res.status, res.r0), (lunaria_vm::VmStatus::Ok, Some(42)));
    let printed = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    assert_eq!(printed, "4217\ntrue\nok\n\n");

    // Verify suffixed names and unsupported argument types are rejected with exact error codes.
    let bad_suffixed_io =
        "import std.io\npub fn main() -> i64\n    io.println_f64(1.0)\n    return 0\nend\n";
    let bad_suffixed_math =
        "import std.math\npub fn main() -> f32\n    return math.abs_f32(-1.0)\nend\n";
    let bad_type = "import std.io\nstruct S\n    x: i64\nend\npub fn main() -> i64\n    io.println(S{ x = 1 })\n    return 0\nend\n";
    for (name, bad_src, expected_code) in [
        ("bad_suffix_io", bad_suffixed_io, "E4001"),
        ("bad_suffix_math", bad_suffixed_math, "E4001"),
        ("bad_type", bad_type, "E3001"),
    ] {
        match rt.compile_module(name, bad_src, Capabilities::default()).unwrap_err() {
            RuntimeError::Compile(ce) => assert!(
                ce.diagnostics.iter().any(|d| d.code == expected_code),
                "{name}: expected {expected_code}, got {:?}",
                ce.diagnostics
            ),
            other => panic!("{name}: expected compile error, got {other:?}"),
        }
    }
}

#[test]
fn e2e_fixture_08_multi_file_stdlib_build_and_run() {
    let entry = fixtures_dir().join("08_host_and_modules/main.luna");
    let out_lbc = std::env::temp_dir().join("lunaria_cli_e2e_08_host_and_modules.lbc");

    let build = build_file(&BuildOptions {
        input: entry.clone(),
        output: Some(out_lbc.clone()),
        strip: false,
        json: false,
    })
    .expect("build 08_host_and_modules");
    assert!(build.status == "ok" && build.bytecode_bytes > 16);

    for input in [entry, out_lbc.clone()] {
        assert_eq!(default_run(input).result, 50);
    }
    let _ = fs::remove_file(&out_lbc);
}

#[test]
fn e2e_milestone2_host_str_vfs_math_and_io() {
    use lunaria_stdlib::{MemoryVfs, register_fs};
    use std::sync::{Arc, Mutex};

    // 1. MemoryVfs + std.fs (write_text, exists, read_text) + @host fn returning str
    let buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let vfs = Arc::new(MemoryVfs::new());
    let mut rt = lunaria_stdlib::runtime::HotReloadRuntime::new(lunaria_cli::LunariaCompiler);
    lunaria_stdlib::register_stdlib_with_writer(rt.hosts_mut(), buf.clone());
    register_fs(rt.hosts_mut(), vfs.clone());
    rt.register_host_fn("make_greeting", |call| {
        let name = call.arg_str(0)?;
        call.ret_str(&format!("Hello from host, {name}!"))
    });

    let src = r#"
import std.fs
import std.math
import std.io

@host
fn make_greeting(name: str) -> str
    return ""
end

pub fn main() -> i64
    let g = make_greeting("LunariaAnnua")
    let wrote = fs.write_text("notes/hello.txt", g)
    let ex = fs.exists("notes/hello.txt")
    let back = fs.read_text("notes/hello.txt")
    io.println(back)

    let a_i = math.abs(-42)
    let m_i = math.min(10, 3)
    let x_i = math.max(10, 3)
    let c_i = math.clamp(99, 0, 50)
    let c_f = math.clamp(1.5, 0.0, 1.0)
    let min_int: i64 = -9223372036854775807 - 1
    let abs_min = math.abs(min_int)
    let nan_val = math.sqrt(-1.0)
    let clamped_nan = math.clamp(nan_val, 0.0, 1.0)
    var nan_check: i64 = 0
    if clamped_nan != clamped_nan then
        nan_check = 1
    end

    let u: u64 = (-1) as u64
    let b8: u8 = 250 as u8
    let i32v: i32 = -7 as i32
    let f32v: f32 = 1.5 as f32
    io.println(u)
    io.println(b8)
    io.println(i32v)
    io.println(f32v)
    io.println(wrote)
    io.println(ex)
    io.println()

    if back == "Hello from host, LunariaAnnua!" and abs_min == min_int and c_f == 1.0 then
        return a_i + m_i + x_i + c_i + nan_check
    end
    return -1
end
"#;
    rt.compile_module("m2", src, Capabilities::default()).expect("compile m2");
    let res = rt.execute("m2", 0).expect("execute m2");
    assert_eq!(res.status, lunaria_vm::VmStatus::Ok);
    // 42 + 3 + 10 + 50 + 1 = 106
    assert_eq!(res.r0, Some(106));
    let out = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
    assert!(out.contains("Hello from host, LunariaAnnua!\n"), "out={out:?}");
    assert!(out.contains("18446744073709551615\n"), "out={out:?}");
    assert!(out.contains("250\n-7\n1.5\ntrue\ntrue\n\n"), "out={out:?}");

    // 2. Declaration-time @host fn validation (E3015)
    let bad_host = r#"
struct Pair
    a: i64
    b: i64
end
@host
fn bad_host_ret() -> Pair
    return Pair{ a = 1, b = 2 }
end
pub fn main() -> i64
    return 0
end
"#;
    let err = lunaria_compiler::compile_source("bad_host.luna", bad_host)
        .expect_err("unsupported @host return type must fail at declaration time");
    assert!(
        err.diagnostics.items.iter().any(|d| d.code == "E3015"),
        "expected E3015, got {:?}",
        err.diagnostics.items
    );
}

#[test]
fn e2e_multi_file_diagnostics_spans_and_human_vs_json_output() {
    let dir = std::env::temp_dir().join("lunaria_cli_diag_spans_test");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // 1. Multi-file lowering error (E4001) in an imported module — must report imported file + exact line/col.
    let helper_e4001 = dir.join("helper_lower.luna");
    let entry_e4001 = dir.join("entry_lower.luna");
    fs::write(
        &helper_e4001,
        "pub fn bad_lower() -> i64\n    let x: i64 = 1\n    let y = weak(x)\n    return 0\nend\n",
    )
    .unwrap();
    fs::write(
        &entry_e4001,
        "import helper_lower\npub fn main() -> i64\n    return helper_lower.bad_lower()\nend\n",
    )
    .unwrap();
    let (code, _out, err_human) = execute(CliCommand::Build(BuildOptions {
        input: entry_e4001.clone(),
        output: None,
        strip: false,
        json: false,
    }));
    assert_eq!(code, 1);
    assert!(err_human.contains("error[E4001]:"), "human={err_human}");
    assert!(err_human.contains("helper_lower.luna:3:"), "human={err_human}");
    assert!(err_human.contains("3 |     let y = weak(x)"), "human={err_human}");
    assert!(err_human.contains('^'), "human={err_human}");

    let (code_j, _out_j, err_json_str) = execute(CliCommand::Build(BuildOptions {
        input: entry_e4001.clone(),
        output: None,
        strip: false,
        json: true,
    }));
    assert_eq!(code_j, 1);
    let err_json: serde_json::Value = serde_json::from_str(&err_json_str).expect("valid json");
    let item = &err_json["items"][0];
    assert_eq!(item["code"], "E4001");
    assert!(item["file"].as_str().unwrap().ends_with("helper_lower.luna"));
    assert_eq!(item["line"], 3);

    // 2. Multi-file checker error (E3001) in an imported module.
    let helper_chk = dir.join("helper_chk.luna");
    let entry_chk = dir.join("entry_chk.luna");
    fs::write(
        &helper_chk,
        "pub fn broken() -> i64\n    let a: NoSuchType = 1\n    return 0\nend\n",
    )
    .unwrap();
    fs::write(
        &entry_chk,
        "import helper_chk\npub fn main() -> i64\n    return helper_chk.broken()\nend\n",
    )
    .unwrap();
    let (code, _out, err_human) = execute(CliCommand::Build(BuildOptions {
        input: entry_chk.clone(),
        output: None,
        strip: false,
        json: false,
    }));
    assert_eq!(code, 1);
    assert!(err_human.contains("error[E3001]:"), "human={err_human}");
    assert!(err_human.contains("helper_chk.luna:2:"), "human={err_human}");
    assert!(err_human.contains("2 |     let a: NoSuchType = 1"), "human={err_human}");

    // 3. Multi-file parser error in an imported module.
    let helper_parse = dir.join("helper_parse.luna");
    let entry_parse = dir.join("entry_parse.luna");
    fs::write(&helper_parse, "pub fn ok() -> i64\n    let x = (\n    return 0\nend\n").unwrap();
    fs::write(
        &entry_parse,
        "import helper_parse\npub fn main() -> i64\n    return helper_parse.ok()\nend\n",
    )
    .unwrap();
    let (code, _out, err_human) = execute(CliCommand::Build(BuildOptions {
        input: entry_parse.clone(),
        output: None,
        strip: false,
        json: false,
    }));
    assert_eq!(code, 1);
    assert!(err_human.contains("helper_parse.luna:"), "human={err_human}");
    assert!(err_human.contains("--> "), "human={err_human}");

    // 4. Multi-file lexer error (unterminated string) in an imported module.
    let helper_lex = dir.join("helper_lex.luna");
    let entry_lex = dir.join("entry_lex.luna");
    fs::write(
        &helper_lex,
        "pub fn bad_lex() -> i64\n    let s = \"unterminated\n    return 0\nend\n",
    )
    .unwrap();
    fs::write(
        &entry_lex,
        "import helper_lex\npub fn main() -> i64\n    return helper_lex.bad_lex()\nend\n",
    )
    .unwrap();
    let (code, _out, err_human) = execute(CliCommand::Build(BuildOptions {
        input: entry_lex.clone(),
        output: None,
        strip: false,
        json: false,
    }));
    assert_eq!(code, 1);
    assert!(err_human.contains("helper_lex.luna:2:"), "human={err_human}");
    assert!(err_human.contains("2 |     let s = \"unterminated"), "human={err_human}");

    // 5. Missing-source (<memory>) graceful fallback in format_compile_error.
    let mem_err =
        lunaria_compiler::compile_source("mem", "pub fn main() -> NoType\n    return 0\nend\n")
            .expect_err("expected compile error");
    let rendered = lunaria_cli::format_compile_error(&mem_err);
    assert!(rendered.contains("error[E3001]:"), "rendered={rendered}");
    assert!(rendered.contains("--> <memory>:1:"), "rendered={rendered}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_lbc_debug_info_strip_and_crc32() {
    let entry = fixtures_dir().join("08_host_and_modules/main.luna");
    let dir = std::env::temp_dir().join("lunaria_m2_debug_strip_test");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let dbg_lbc = dir.join("with_debug.lbc");
    let stripped_lbc = dir.join("stripped.lbc");

    // 1. CLI --strip flag parsing
    assert_eq!(
        parse_args(["build", "app.luna", "--strip", "-o", "app.lbc"]).unwrap(),
        CliCommand::Build(BuildOptions {
            input: PathBuf::from("app.luna"),
            output: Some(PathBuf::from("app.lbc")),
            strip: true,
            json: false,
        })
    );

    // 2. Build with debug info (default) and with --strip
    let rep_dbg = build_file(&BuildOptions {
        input: entry.clone(),
        output: Some(dbg_lbc.clone()),
        strip: false,
        json: false,
    })
    .expect("build with debug");
    let rep_strip = build_file(&BuildOptions {
        input: entry.clone(),
        output: Some(stripped_lbc.clone()),
        strip: true,
        json: false,
    })
    .expect("build stripped");
    assert!(
        rep_strip.bytecode_bytes < rep_dbg.bytecode_bytes,
        "stripped ({}) must be smaller than debug ({})",
        rep_strip.bytecode_bytes,
        rep_dbg.bytecode_bytes
    );

    // 3. Round-trip decode with debug info: verify normalized relative paths, func_names, and lookup_location
    let dbg_bytes = fs::read(&dbg_lbc).unwrap();
    let dbg_mod = lunaria_vm::Module::decode(&dbg_bytes).expect("decode debug .lbc");
    let dbg = dbg_mod.debug.as_ref().expect("debug info present");
    assert_eq!(dbg.func_names.len(), dbg_mod.functions.len());
    assert!(
        dbg.files.iter().all(|f| !f.starts_with('/') && !f.contains('\\')),
        "files={:?}",
        dbg.files
    );
    assert!(dbg.files.iter().any(|f| f == "main.luna"), "files={:?}", dbg.files);
    assert!(dbg.files.iter().any(|f| f == "scoring.luna"), "files={:?}", dbg.files);
    assert!(dbg.func_names.iter().any(|n| n == "scoring.clamp_score"), "fns={:?}", dbg.func_names);
    assert!(dbg.func_name(0) == Some("main"));
    let scoring_idx = dbg
        .func_names
        .iter()
        .position(|n| n == "scoring.clamp_score")
        .expect("scoring.clamp_score index");
    let scoring_pc = dbg_mod.functions[scoring_idx].entry_pc;
    let (loc_file, loc_line) = dbg.lookup_location(scoring_pc).expect("lookup scoring.clamp_score");
    assert_eq!(loc_file, "scoring.luna");
    assert!(loc_line >= 1);

    // 4. Round-trip decode stripped .lbc: no debug section, no filenames/func_names in raw bytes
    let strip_bytes = fs::read(&stripped_lbc).unwrap();
    let strip_mod = lunaria_vm::Module::decode(&strip_bytes).expect("decode stripped .lbc");
    assert!(strip_mod.debug.is_none());
    let strip_lossy = String::from_utf8_lossy(&strip_bytes);
    assert!(!strip_lossy.contains("scoring.luna"));
    assert!(!strip_lossy.contains("clamp_score"));
    assert!(!strip_lossy.contains("main.luna"));

    // 5. Both execute identically
    assert_eq!(default_run(dbg_lbc.clone()).result, 50);
    assert_eq!(default_run(stripped_lbc.clone()).result, 50);

    // 6. CRC32 catches corruption in both debug and stripped .lbc
    for mut corrupted in [dbg_bytes, strip_bytes] {
        let mid = corrupted.len() / 2;
        corrupted[mid] ^= 0xFF;
        assert!(matches!(
            lunaria_vm::Module::decode(&corrupted),
            Err(lunaria_vm::DecodeError::ChecksumMismatch { .. })
        ));
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn e2e_u64_fuel_default_unlimited_and_weighted_costs() {
    // 1. `lunac run` executes benches/c_vs_luna/05_quicksort.luna cleanly WITHOUT --fuel
    let quicksort =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../benches/c_vs_luna/05_quicksort.luna");
    let rep = default_run(quicksort.clone());
    assert_eq!(rep.status, "OK");
    assert!(rep.fuel_remaining > u64::MAX - 100_000_000);

    // 2. Explicit --fuel traps with TrapFuel and captures a stack trace
    let err = run_file(&RunOptions {
        input: quicksort,
        entry: None,
        fuel: Some(50),
        json: false,
    })
    .expect_err("tiny fuel budget must trap");
    match err {
        CliError::RuntimeTrap {
            status,
            fuel_remaining,
            trace,
        } => {
            assert_eq!(status, lunaria_vm::VmStatus::TrapFuel);
            assert_eq!(fuel_remaining, 0);
            assert!(!trace.frames.is_empty(), "trap must include stack trace");
        }
        other => panic!("expected RuntimeTrap(TrapFuel), got {other:?}"),
    }

    // 3. Heavy ops (str concat / map alloc) consume proportionally more fuel than a simple int loop
    let simple_src = r#"
pub fn main() -> i64
    var i: i64 = 0
    var s: i64 = 0
    while i < 100 do
        s = s + i
        i = i + 1
    end
    return s
end
"#;
    let heavy_src = r#"
pub fn main() -> i64
    var i: i64 = 0
    var total: i64 = 0
    while i < 100 do
        let s = "hello_lunaria_" + "world_12345678"
        total = total + s.len()
        i = i + 1
    end
    return total
end
"#;
    let simple_out = lunaria_compiler::compile_source("simple_fuel", simple_src).unwrap();
    let heavy_out = lunaria_compiler::compile_source("heavy_fuel", heavy_src).unwrap();
    let mut vm_s = lunaria_vm::Vm::new(&simple_out.module);
    let mut vm_h = lunaria_vm::Vm::new(&heavy_out.module);
    vm_s.set_fuel(1_000_000);
    vm_h.set_fuel(1_000_000);
    assert_eq!(vm_s.run(0), lunaria_vm::VmStatus::Ok);
    assert_eq!(vm_h.run(0), lunaria_vm::VmStatus::Ok);
    let simple_used = 1_000_000 - vm_s.fuel();
    let heavy_used = 1_000_000 - vm_h.fuel();
    assert!(
        heavy_used > simple_used * 5,
        "expected heavy str-concat loop ({heavy_used}) to consume >5x simple int loop ({simple_used})"
    );
}

#[test]
fn e2e_runtime_stack_trace_debug_and_stripped() {
    let dir = std::env::temp_dir().join(format!("lunaria_m3_trace_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let helper_path = dir.join("scoring.luna");
    let main_path = dir.join("main.luna");
    std::fs::write(
        &helper_path,
        "\
pub fn clamp_score(i: i64) -> i64
    let a = [10, 20]
    return a[i]
end
",
    )
    .unwrap();
    std::fs::write(
        &main_path,
        "\
import scoring

pub fn main() -> i64
    return scoring.clamp_score(5)
end
",
    )
    .unwrap();

    // 1. Debug build -> human-readable trace with function names, files, and line numbers
    let dbg_lbc = dir.join("debug.lbc");
    lunaria_cli::build_file(&lunaria_cli::BuildOptions {
        input: main_path.clone(),
        output: Some(dbg_lbc.clone()),
        json: false,
        strip: false,
    })
    .unwrap();
    let err = lunaria_cli::run_file(&lunaria_cli::RunOptions {
        input: dbg_lbc,
        entry: None,
        fuel: None,
        json: false,
    })
    .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("runtime trap: TrapOob"), "{text}");
    assert!(text.contains("scoring.clamp_score"), "{text}");
    assert!(text.contains("scoring.luna:3"), "{text}");
    assert!(text.contains("main ("), "{text}");
    let json: serde_json::Value = serde_json::from_str(&err.to_json()).unwrap();
    assert_eq!(json["kind"], "trap");
    assert!(json["frames"].as_array().unwrap().len() >= 2);

    // 2. Stripped build -> fn#N (+0xXXXX) trace without filenames/function names
    let strip_lbc = dir.join("stripped.lbc");
    lunaria_cli::build_file(&lunaria_cli::BuildOptions {
        input: main_path,
        output: Some(strip_lbc.clone()),
        json: false,
        strip: true,
    })
    .unwrap();
    let err_s = lunaria_cli::run_file(&lunaria_cli::RunOptions {
        input: strip_lbc,
        entry: None,
        fuel: None,
        json: false,
    })
    .unwrap_err();
    let text_s = err_s.to_string();
    assert!(text_s.contains("runtime trap: TrapOob"), "{text_s}");
    assert!(text_s.contains("at fn#"), "{text_s}");
    assert!(!text_s.contains("scoring.luna"), "{text_s}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn p1_cli_entry_flag_and_corrupted_lbc_human_and_json() {
    let dir = std::env::temp_dir().join(format!("lunaria_p1_cli_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let src = dir.join("multi_entry.luna");
    fs::write(
        &src,
        "pub fn main() -> i64\n    return 1\nend\npub fn alt_entry() -> i64\n    return 77\nend\n",
    )
    .unwrap();

    let out_lbc = dir.join("multi_entry.lbc");
    let build = run_lunac(
        &["build", src.to_str().unwrap(), "-o", out_lbc.to_str().unwrap(), "--json"],
        true,
    );
    assert_eq!(build["status"], "ok");

    // 1. `lunac run --entry <fn>` executes the requested entry function (by name for .luna, by index for .lbc).
    let run_alt_src =
        run_lunac(&["run", src.to_str().unwrap(), "--entry", "alt_entry", "--json"], true);
    assert_eq!(run_alt_src["status"], "OK");
    assert_eq!(run_alt_src["result"], 77);

    let run_alt_lbc =
        run_lunac(&["run", out_lbc.to_str().unwrap(), "--entry", "2", "--json"], true);
    assert_eq!(run_alt_lbc["status"], "OK");
    assert_eq!(run_alt_lbc["result"], 77);

    // 2. Corrupted .lbc reports clean errors in both human and --json modes.
    let mut bad_bytes = fs::read(&out_lbc).unwrap();
    let mid = bad_bytes.len() / 2;
    bad_bytes[mid] ^= 0xFF;
    let bad_lbc = dir.join("corrupt.lbc");
    fs::write(&bad_lbc, &bad_bytes).unwrap();

    let json_err = run_lunac(&["run", bad_lbc.to_str().unwrap(), "--json"], false);
    assert_eq!(json_err["kind"], "decode");
    assert!(
        json_err["message"].as_str().is_some_and(|m| m.contains("ChecksumMismatch")),
        "got: {json_err}"
    );

    let human_out = Command::new(env!("CARGO_BIN_EXE_lunac"))
        .args(["run", bad_lbc.to_str().unwrap()])
        .output()
        .expect("spawn lunac");
    assert!(!human_out.status.success());
    let stderr = String::from_utf8_lossy(&human_out.stderr);
    assert!(stderr.contains("ChecksumMismatch"), "stderr={stderr}");

    let _ = fs::remove_dir_all(&dir);
}
