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
    let src = fs::read_to_string(fixtures_dir().join("06_declarative_ui_and_capabilities.luna"))
        .expect("read fixture 06");
    for id in
        ["no_alloc_violation", "arena_holds_arc", "arena_escape_to_ref", "readonly_append_mutation"]
    {
        let marker = format!("-- NEGATIVE_TEST[{id}]:");
        let start = src.find(&marker).unwrap_or_else(|| panic!("missing `{marker}`"));
        let snippet: String = src[start + marker.len()..]
            .lines()
            .skip(1)
            .take_while(|l| !l.trim().is_empty())
            .filter_map(|l| l.strip_prefix("-- "))
            .filter(|s| !s.starts_with("Heap ") && !s.starts_with("Arena ") && !s.starts_with("`@"))
            .flat_map(|s| [s, "\n"])
            .collect();
        assert!(!snippet.trim().is_empty(), "empty extracted negative snippet for `{id}`");

        let res =
            compile_source(&format!("fixture_06_negative_{id}"), &format!("{src}\n{snippet}\n"));
        assert!(res.is_err(), "expected negative test `{id}` to fail, got Ok\n{snippet}");
    }
}

#[test]
fn e2e_fixture_07_cross_file_build_and_run() {
    let entry = fixtures_dir().join("07_cross_file/main.luna");
    let out_lbc = std::env::temp_dir().join("lunaria_cli_e2e_07_cross_file.lbc");

    let build = build_file(&BuildOptions {
        input: entry.clone(),
        output: Some(out_lbc.clone()),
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
fn cli_arg_parser_and_hot_reload_runtime() {
    assert_eq!(parse_args(["--help"]).unwrap(), CliCommand::Help);
    let (code, stdout, _) = execute(CliCommand::Help);
    assert!(code == 0 && stdout.contains("lunac build"));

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
    let mut rt = new_hot_reload_runtime();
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

    // Verify suffixed names and unsupported argument types are rejected at compile time.
    let bad_suffixed_io =
        "import std.io\npub fn main() -> i64\n    io.println_f64(1.0)\n    return 0\nend\n";
    assert!(rt.compile_module("bad_suffix_io", bad_suffixed_io, Capabilities::default()).is_err());
    let bad_suffixed_math =
        "import std.math\npub fn main() -> f32\n    return math.abs_f32(-1.0)\nend\n";
    assert!(
        rt.compile_module("bad_suffix_math", bad_suffixed_math, Capabilities::default()).is_err()
    );
    let bad_type = "import std.io\nstruct S\n    x: i64\nend\npub fn main() -> i64\n    io.println(S{ x = 1 })\n    return 0\nend\n";
    assert!(rt.compile_module("bad_type", bad_type, Capabilities::default()).is_err());
}

#[test]
fn e2e_fixture_08_multi_file_stdlib_build_and_run() {
    let entry = fixtures_dir().join("08_host_and_modules/main.luna");
    let out_lbc = std::env::temp_dir().join("lunaria_cli_e2e_08_host_and_modules.lbc");

    let build = build_file(&BuildOptions {
        input: entry.clone(),
        output: Some(out_lbc.clone()),
        json: false,
    })
    .expect("build 08_host_and_modules");
    assert!(build.status == "ok" && build.bytecode_bytes > 16);

    for input in [entry, out_lbc.clone()] {
        assert_eq!(default_run(input).result, 50);
    }
    let _ = fs::remove_file(&out_lbc);
}
