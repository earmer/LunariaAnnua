use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lunaria_cli::*;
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
    assert_eq!(default_run(fixtures_dir().join("01_basics.luna")).result, 207, "01_basics.luna");
}

#[test]
fn e2e_unsupported_fixture_constructs_are_compile_errors() {
    for (fixture, code, message) in [
        ("02_structs_and_enums.luna", "E3900", "unsupported"),
        ("03_collections_and_slices.luna", "E3900", "unsupported"),
        ("04_errors_and_optionals.luna", "E3900", "unsupported"),
        ("05_closures_and_arc.luna", "E3900", "unsupported"),
        ("06_declarative_ui_and_capabilities.luna", "E3900", "unsupported"),
    ] {
        let error = lunaria_compiler::compile_file(&fixtures_dir().join(fixture))
            .expect_err("fixture must report unsupported codegen");
        let diagnostics = error.to_json().unwrap();
        assert!(diagnostics.contains(code) && diagnostics.contains(message), "{diagnostics}");
    }
}

#[test]
fn cli_binary_build_run_json_and_errors() {
    let fixture = fixtures_dir().join("01_basics.luna");
    let out_lbc = std::env::temp_dir().join("lunaria_cli_bin_test.lbc");
    let bad_src = std::env::temp_dir().join("lunaria_cli_bad_syntax.luna");
    fs::write(&bad_src, "fn broken( {\n").expect("write bad source");
    let (fix, lbc, bad) =
        (fixture.to_str().unwrap(), out_lbc.to_str().unwrap(), bad_src.to_str().unwrap());

    assert_eq!(run_lunac(&["build", fix, "-o", lbc, "--json"], true)["status"], "ok");

    let run_json = run_lunac(&["run", lbc, "--fuel", "50000", "--json"], true);
    assert_eq!(run_json["status"], "OK");
    assert_eq!(run_json["result"], 207);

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
fn e2e_custom_host_callbacks() {
    let src = r#"
@host
fn add_bonus(x: f64, y: f64) -> i64
    return 0
end

pub fn main() -> i64
    return add_bonus(17.0, 25.0)
end
"#;
    let mut rt = lunaria_stdlib::runtime::HotReloadRuntime::new(lunaria_cli::LunariaCompiler);
    rt.register_host_fn("add_bonus", |call| {
        let a = call.arg_f64(0)?;
        let b = call.arg_f64(1)?;
        call.ret_i64((a + b) as i64)
    });
    let info = rt.compile_module("host_demo", src, Capabilities::default()).expect("compile host");
    assert_eq!(info.generation, 1);
    let res = rt.execute("host_demo", 0).expect("execute host");
    assert_eq!((res.status, res.r0), (lunaria_vm::VmStatus::Ok, Some(42)));
}

#[test]
fn e2e_host_str_and_validation() {
    let mut rt = lunaria_stdlib::runtime::HotReloadRuntime::new(lunaria_cli::LunariaCompiler);
    rt.register_host_fn("make_greeting", |call| {
        let name = call.arg_str(0)?;
        call.ret_str(&format!("Hello from host, {name}!"))
    });

    let src = r#"
@host
fn make_greeting(name: str) -> str
    return ""
end

pub fn main() -> i64
    let g = make_greeting("LunariaAnnua")
    if g == "Hello from host, LunariaAnnua!" then
        return 106
    end
    return -1
end
"#;
    rt.compile_module("m2", src, Capabilities::default()).expect("compile m2");
    let res = rt.execute("m2", 0).expect("execute m2");
    assert_eq!(res.status, lunaria_vm::VmStatus::Ok);
    assert_eq!(res.r0, Some(106));

    // Declaration-time @host fn validation (E3015)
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
fn e2e_diagnostics_spans_and_human_vs_json_output() {
    let dir = std::env::temp_dir().join("lunaria_cli_diag_spans_test");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    // 1. Unsupported syntax error (E3900) — must report file + exact line/col.
    let entry_e3900 = dir.join("entry_unsupported.luna");
    fs::write(
        &entry_e3900,
        "pub fn main() -> i64\n    let x: i64 = 1\n    let y = weak(x)\n    return 0\nend\n",
    )
    .unwrap();
    let (code, _out, err_human) = execute(CliCommand::Build(BuildOptions {
        input: entry_e3900.clone(),
        output: None,
        strip: false,
        json: false,
    }));
    assert_eq!(code, 1);
    assert!(err_human.contains("error[E3900]:"), "human={err_human}");
    assert!(err_human.contains("entry_unsupported.luna:3:"), "human={err_human}");
    assert!(err_human.contains("3 |     let y = weak(x)"), "human={err_human}");
    assert!(err_human.contains('^'), "human={err_human}");

    let (code_j, _out_j, err_json_str) = execute(CliCommand::Build(BuildOptions {
        input: entry_e3900.clone(),
        output: None,
        strip: false,
        json: true,
    }));
    assert_eq!(code_j, 1);
    let err_json: serde_json::Value = serde_json::from_str(&err_json_str).expect("valid json");
    let item = &err_json["items"][0];
    assert_eq!(item["code"], "E3900");
    assert!(item["file"].as_str().unwrap().ends_with("entry_unsupported.luna"));
    assert_eq!(item["line"], 3);

    // 2. Checker error (E3001).
    let entry_chk = dir.join("entry_chk.luna");
    fs::write(&entry_chk, "pub fn main() -> i64\n    let a: NoSuchType = 1\n    return 0\nend\n")
        .unwrap();
    let (code, _out, err_human) = execute(CliCommand::Build(BuildOptions {
        input: entry_chk.clone(),
        output: None,
        strip: false,
        json: false,
    }));
    assert_eq!(code, 1);
    assert!(err_human.contains("error[E3001]:"), "human={err_human}");
    assert!(err_human.contains("entry_chk.luna:2:"), "human={err_human}");
    assert!(err_human.contains("2 |     let a: NoSuchType = 1"), "human={err_human}");

    // 3. Parser error.
    let entry_parse = dir.join("entry_parse.luna");
    fs::write(&entry_parse, "pub fn main() -> i64\n    let x = (\n    return 0\nend\n").unwrap();
    let (code, _out, err_human) = execute(CliCommand::Build(BuildOptions {
        input: entry_parse.clone(),
        output: None,
        strip: false,
        json: false,
    }));
    assert_eq!(code, 1);
    assert!(err_human.contains("entry_parse.luna:"), "human={err_human}");
    assert!(err_human.contains("--> "), "human={err_human}");

    // 4. Lexer error (unterminated string).
    let entry_lex = dir.join("entry_lex.luna");
    fs::write(&entry_lex, "pub fn main() -> i64\n    let s = \"unterminated\n    return 0\nend\n")
        .unwrap();
    let (code, _out, err_human) = execute(CliCommand::Build(BuildOptions {
        input: entry_lex.clone(),
        output: None,
        strip: false,
        json: false,
    }));
    assert_eq!(code, 1);
    assert!(err_human.contains("entry_lex.luna:2:"), "human={err_human}");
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
    let entry = fixtures_dir().join("01_basics.luna");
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
    assert!(dbg.files.iter().any(|f| f == "01_basics.luna"), "files={:?}", dbg.files);
    assert!(dbg.func_names.iter().any(|n| n == "factorial"), "fns={:?}", dbg.func_names);
    assert!(dbg.func_name(0) == Some("main"));
    let fact_idx = dbg.func_names.iter().position(|n| n == "factorial").expect("factorial index");
    let fact_pc = dbg_mod.functions[fact_idx].entry_pc;
    let (loc_file, loc_line) = dbg.lookup_location(fact_pc).expect("lookup factorial");
    assert_eq!(loc_file, "01_basics.luna");
    assert!(loc_line >= 1);

    // 4. Round-trip decode stripped .lbc: no debug section, no filenames/func_names in raw bytes
    let strip_bytes = fs::read(&stripped_lbc).unwrap();
    let strip_mod = lunaria_vm::Module::decode(&strip_bytes).expect("decode stripped .lbc");
    assert!(strip_mod.debug.is_none());
    let strip_lossy = String::from_utf8_lossy(&strip_bytes);
    assert!(!strip_lossy.contains("01_basics.luna"));
    assert!(!strip_lossy.contains("factorial"));

    // 5. Both execute identically
    assert_eq!(default_run(dbg_lbc.clone()).result, 207);
    assert_eq!(default_run(stripped_lbc.clone()).result, 207);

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

    let main_path = dir.join("main.luna");
    std::fs::write(
        &main_path,
        "\
fn clamp_score(i: i64) -> i64
    let a = [10, 20]
    return a[i]
end

pub fn main() -> i64
    return clamp_score(5)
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
    assert!(text.contains("clamp_score"), "{text}");
    assert!(text.contains("main.luna:3"), "{text}");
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
    assert!(!text_s.contains("main.luna"), "{text_s}");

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
