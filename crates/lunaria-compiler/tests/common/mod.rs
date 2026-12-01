#![allow(dead_code)]

use std::path::{Path, PathBuf};

use lunaria_compiler::{compile_file, compile_source};
use lunaria_vm::{LBC_MAGIC, Module, Vm, VmStatus};

pub fn run_source(src: &str) -> u64 {
    execute_source(src, VmStatus::Ok)
}

pub fn execute_source(src: &str, status: VmStatus) -> u64 {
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

pub fn run_file(path: &Path) -> u64 {
    let out = compile_file(path).unwrap_or_else(|e| {
        panic!("compilation of {} failed: {}", path.display(), e.to_json().unwrap_or_default());
    });
    let mut vm = Vm::new(&out.module);
    assert_eq!(vm.run(0), VmStatus::Ok);
    assert_eq!(vm.arc_live_count(), 0, "ARC leak detected after running {}", path.display());
    vm.reg(0).expect("r0 present")
}

pub fn assert_compile_err_code(name: &str, src: &str, expected_code: &str) {
    let err = compile_source(name, src).expect_err(name);
    assert!(
        err.diagnostics.items.iter().any(|d| d.code == expected_code),
        "{name}: expected {expected_code}, got {:?}",
        err.diagnostics.items
    );
}

pub fn temp_workspace(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lunaria_test_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
