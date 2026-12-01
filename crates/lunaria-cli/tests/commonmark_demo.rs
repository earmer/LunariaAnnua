//! CommonMark 0.31.2 regression suite, promoted from the `demo/` playground.
//!
//! Runs the real `lunac` binary against `demo/main.luna` from the workspace root so the
//! suite's relative `fs` paths resolve. The program self-reports one `[PASS]` line per
//! case and returns the number of failures; the only file it writes is the ignored
//! `demo/sample.html` artifact, never a tracked source file.

use std::path::{Path, PathBuf};
use std::process::Command;

/// `check(...)` cases in `demo/main.luna` plus the `demo/sample.md` file-I/O roundtrip.
const EXPECTED_CASES: usize = 20;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("workspace root")
}

#[test]
fn commonmark_demo_suite_passes() {
    let root = workspace_root();
    let demo = root.join("demo/main.luna");
    assert!(demo.is_file(), "missing demo suite at {}", demo.display());

    let out = Command::new(env!("CARGO_BIN_EXE_lunac"))
        .current_dir(&root)
        .args(["run", "demo/main.luna"])
        .output()
        .expect("spawn lunac");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    assert!(out.status.success(), "lunac run failed: {stderr}");
    assert!(!stdout.contains("[FAIL]"), "CommonMark failures:\n{stdout}");
    assert_eq!(
        stdout.matches("[PASS]").count(),
        EXPECTED_CASES,
        "unexpected CommonMark case count:\n{stdout}"
    );
    assert!(
        stdout.contains("ALL COMMONMARK TESTS PASSED"),
        "suite did not reach its summary line:\n{stdout}"
    );
}
