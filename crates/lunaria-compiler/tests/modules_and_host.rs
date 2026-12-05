//! Import rejection and `@host fn` compilation tests.

mod common;

use common::temp_workspace;
use lunaria_compiler::compile_file;

#[test]
fn import_declarations_are_rejected_with_e3900() {
    let base = temp_workspace("import_rejected");
    std::fs::write(
        base.join("main.luna"),
        "import leaf\npub fn main() -> i64\n    return 0\nend\n",
    )
    .unwrap();
    let err = compile_file(&base.join("main.luna")).expect_err("import must fail");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E3900"), "{:?}", err.diagnostics.items);
    let _ = std::fs::remove_dir_all(&base);
}
