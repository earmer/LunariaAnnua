//! Multi-file module resolution, visibility enforcement, diamond imports, and cross-module consts.

mod common;

use common::{run_file, temp_workspace};
use lunaria_compiler::compile_file;

#[test]
fn transitive_relative_imports_and_duplicate_name_isolation() {
    let base = temp_workspace("transitive_imports");
    std::fs::create_dir_all(base.join("sub")).unwrap();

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

    // mid.compute(5) = 17, mod_a.calc(3) = 13, mod_b.calc(4) = 400 -> 430
    assert_eq!(run_file(&base.join("main.luna")), 430);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn missing_module_import_reports_e2001() {
    let base = temp_workspace("missing_import");
    std::fs::write(
        base.join("missing.luna"),
        "import does_not_exist\npub fn main() -> i64\n    return 0\nend\n",
    )
    .unwrap();
    let err = compile_file(&base.join("missing.luna")).expect_err("missing import must fail");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E2001"), "{:?}", err.diagnostics.items);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn cyclic_module_import_reports_e2002() {
    let base = temp_workspace("cyclic_import");
    std::fs::write(
        base.join("cyc_a.luna"),
        "import cyc_b\npub fn main() -> i64\n    return cyc_b.f()\nend\n",
    )
    .unwrap();
    std::fs::write(base.join("cyc_b.luna"), "import cyc_a\npub fn f() -> i64\n    return 1\nend\n")
        .unwrap();
    let err = compile_file(&base.join("cyc_a.luna")).expect_err("cyclic import must fail");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E2002"), "{:?}", err.diagnostics.items);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn visibility_matrix_rejects_private_fn_field_and_enum() {
    let vis_dir = temp_workspace("vis_matrix");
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
        let err = compile_file(&vis_dir.join(fname)).expect_err(fname);
        assert!(err.diagnostics.items.iter().any(|d| d.code == "E3004"), "{fname}: {err:?}");
    }
    let _ = std::fs::remove_dir_all(&vis_dir);
}

#[test]
fn diamond_imports_isolate_private_helpers() {
    let dia_dir = temp_workspace("diamond_imports");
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

    assert_eq!(run_file(&dia_dir.join("a.luna")), 220);
    let _ = std::fs::remove_dir_all(&dia_dir);
}

#[test]
fn cross_module_pub_const_and_private_item_errors() {
    let base = temp_workspace("cross_mod_consts");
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
        "import defs\nconst LOCAL: i64 = 23\npub fn main() -> i64\n    return defs.BASE + LOCAL\nend\n",
    )
    .unwrap();
    assert_eq!(run_file(&base.join("ok_main.luna")), 123);

    for (fname, body, code) in [
        (
            "bad_priv_const.luna",
            "import defs\npub fn main() -> i64\n    return defs.SECRET\nend\n",
            "E3004",
        ),
        (
            "bad_priv_struct.luna",
            "import defs\npub fn main(p: defs.PrivateStruct) -> i64\n    return p.x\nend\n",
            "E3004",
        ),
        (
            "bad_missing_type.luna",
            "import defs\npub fn main(p: defs.DoesNotExist) -> i64\n    return 0\nend\n",
            "E3001",
        ),
    ] {
        std::fs::write(base.join(fname), body).unwrap();
        let err = compile_file(&base.join(fname)).expect_err(fname);
        assert!(err.diagnostics.items.iter().any(|d| d.code == code), "{fname}: {err:?}");
    }
    let _ = std::fs::remove_dir_all(&base);
}
