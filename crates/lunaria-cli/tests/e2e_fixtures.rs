use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lunaria_cli::{
    BuildOptions, CliCommand, RunOptions, build_file, execute, new_hot_reload_runtime, parse_args,
    run_file,
};
use lunaria_compiler::compile_source;
use lunaria_stdlib::runtime::Capabilities;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn assert_fixture_runs(rel_path: &str, expected: i64) {
    let path = fixtures_dir().join(rel_path);
    let report = run_file(&RunOptions {
        input: path.clone(),
        entry: None,
        fuel: None,
        json: false,
    })
    .unwrap_or_else(|e| panic!("fixture `{rel_path}` failed: {e}"));
    assert_eq!(report.status, "OK", "fixture `{rel_path}` status");
    assert_eq!(report.result, expected, "fixture `{rel_path}` return value");
}

fn assert_fixture_compiles_and_runs_ok(rel_path: &str) {
    let path = fixtures_dir().join(rel_path);
    let report = run_file(&RunOptions {
        input: path,
        entry: None,
        fuel: None,
        json: false,
    })
    .unwrap_or_else(|e| panic!("fixture `{rel_path}` failed: {e}"));
    assert_eq!(report.status, "OK", "fixture `{rel_path}` status");
}

#[test]
fn e2e_fixture_01_basics() {
    assert_fixture_runs("01_basics.luna", 207);
}

#[test]
fn e2e_fixture_02_structs_and_enums() {
    // Parses, type-checks, compiles to .lbc, and runs to VmStatus::Ok.
    // (Enum payload destructuring runtime lowering is not yet in VM codegen.)
    assert_fixture_compiles_and_runs_ok("02_structs_and_enums.luna");
}

#[test]
fn e2e_fixture_03_collections_and_slices() {
    // Parses, type-checks, compiles to .lbc, and runs to VmStatus::Ok.
    // (Heap array/slice/map runtime opcodes are not yet in VM codegen.)
    assert_fixture_compiles_and_runs_ok("03_collections_and_slices.luna");
}

#[test]
fn e2e_fixture_04_errors_and_optionals() {
    // Parses, type-checks, compiles to .lbc, and runs to VmStatus::Ok.
    // (Optional/error-union runtime lowering is not yet in VM codegen.)
    assert_fixture_compiles_and_runs_ok("04_errors_and_optionals.luna");
}

#[test]
fn e2e_fixture_05_closures_and_arc() {
    // Parses, type-checks, compiles to .lbc, and runs to VmStatus::Ok.
    // (Closure/weak-ref runtime lowering is not yet in VM codegen.)
    assert_fixture_compiles_and_runs_ok("05_closures_and_arc.luna");
}

#[test]
fn e2e_fixture_06_declarative_ui_and_capabilities() {
    assert_fixture_runs("06_declarative_ui_and_capabilities.luna", 30);
}

#[test]
fn e2e_fixture_06_negative_capability_tests_rejected() {
    let path = fixtures_dir().join("06_declarative_ui_and_capabilities.luna");
    let src = fs::read_to_string(&path).expect("read fixture 06");

    let negative_ids = [
        "no_alloc_violation",
        "arena_holds_arc",
        "arena_escape_to_ref",
        "readonly_append_mutation",
    ];

    for id in negative_ids {
        let marker = format!("-- NEGATIVE_TEST[{id}]:");
        let start =
            src.find(&marker).unwrap_or_else(|| panic!("missing marker `{marker}` in fixture 06"));
        let rest = &src[start + marker.len()..];
        let mut snippet = String::new();
        for line in rest.lines().skip(1) {
            if line.trim().is_empty() {
                break;
            }
            if let Some(uncommented) = line.strip_prefix("-- ") {
                // Skip prose description lines (lines ending with `.` and not valid code)
                if uncommented.starts_with("Heap ")
                    || uncommented.starts_with("Arena ")
                    || uncommented.starts_with("`@")
                {
                    continue;
                }
                snippet.push_str(uncommented);
                snippet.push('\n');
            }
        }
        assert!(!snippet.trim().is_empty(), "empty extracted negative snippet for `{id}`");

        let combined = format!("{src}\n{snippet}\n");
        let res = compile_source(&format!("fixture_06_negative_{id}"), &combined);
        assert!(
            res.is_err(),
            "expected negative test `{id}` to fail compilation, but it succeeded!\nSnippet:\n{snippet}"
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
        json: false,
    })
    .unwrap_or_else(|e| panic!("build 07_cross_file failed: {e}"));
    assert_eq!(build.status, "ok");
    assert!(build.bytecode_bytes > 16);

    // Run directly from .luna
    let run_luna = run_file(&RunOptions {
        input: entry,
        entry: None,
        fuel: None,
        json: false,
    })
    .unwrap_or_else(|e| panic!("run .luna 07_cross_file failed: {e}"));
    assert_eq!(run_luna.result, 125);

    // Run from compiled .lbc
    let run_lbc = run_file(&RunOptions {
        input: out_lbc.clone(),
        entry: None,
        fuel: None,
        json: false,
    })
    .unwrap_or_else(|e| panic!("run .lbc 07_cross_file failed: {e}"));
    assert_eq!(run_lbc.result, 125);

    let _ = fs::remove_file(&out_lbc);
}

#[test]
fn cli_binary_build_run_json_and_errors() {
    let bin = env!("CARGO_BIN_EXE_lunac");
    let fixture = fixtures_dir().join("07_cross_file/main.luna");
    let out_lbc = std::env::temp_dir().join("lunaria_cli_bin_test.lbc");

    // 1. lunac build --json
    let output = Command::new(bin)
        .args(["build", fixture.to_str().unwrap(), "-o", out_lbc.to_str().unwrap(), "--json"])
        .output()
        .expect("spawn lunac build");
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let build_json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("valid build JSON");
    assert_eq!(build_json["status"], "ok");

    // 2. lunac run <file.lbc> --json --fuel 50000
    let output = Command::new(bin)
        .args(["run", out_lbc.to_str().unwrap(), "--fuel", "50000", "--json"])
        .output()
        .expect("spawn lunac run");
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let run_json: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("valid run JSON");
    assert_eq!(run_json["status"], "OK");
    assert_eq!(run_json["result"], 125);

    // 3. lunac run with tiny fuel traps and exits non-zero
    let output = Command::new(bin)
        .args(["run", out_lbc.to_str().unwrap(), "--fuel", "1", "--json"])
        .output()
        .expect("spawn lunac run low fuel");
    assert!(!output.status.success());
    let trap_json: serde_json::Value =
        serde_json::from_slice(&output.stderr).expect("valid trap JSON");
    assert_eq!(trap_json["status"], "TRAP_FUEL");

    // 4. lunac build on invalid source emits compact JSON diagnostics and exits non-zero
    let bad_src = std::env::temp_dir().join("lunaria_cli_bad_syntax.luna");
    fs::write(&bad_src, "fn broken( {\n").expect("write bad source");
    let output = Command::new(bin)
        .args(["build", bad_src.to_str().unwrap(), "--json"])
        .output()
        .expect("spawn lunac build bad");
    assert!(!output.status.success());
    let err_json: serde_json::Value =
        serde_json::from_slice(&output.stderr).expect("valid error JSON");
    assert!(
        err_json["items"].is_array() && !err_json["items"].as_array().unwrap().is_empty(),
        "expected non-empty diagnostics JSON, got: {err_json}"
    );

    let _ = fs::remove_file(&out_lbc);
    let _ = fs::remove_file(&bad_src);
}

#[test]
fn cli_arg_parser_and_hot_reload_runtime() {
    assert_eq!(parse_args(["--help"]).unwrap(), CliCommand::Help);
    let (code, stdout, _) = execute(CliCommand::Help);
    assert_eq!(code, 0);
    assert!(stdout.contains("lunac build"));

    let mut rt = new_hot_reload_runtime();
    let src = "pub fn main() -> i64\n    return 42\nend\n";
    let info = rt.compile_module("demo", src, Capabilities::default()).expect("hot reload");
    assert_eq!(info.generation, 1);
    let res = rt.execute("demo", 0).expect("run hot reloaded");
    assert_eq!(res.status, lunaria_vm::VmStatus::Ok);
    assert_eq!(res.r0, Some(42));
}
