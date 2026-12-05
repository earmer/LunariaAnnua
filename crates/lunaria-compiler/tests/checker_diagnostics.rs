//! Pure frontend checker and lowering diagnostic tests (zero VM execution).

mod common;

use common::assert_compile_err_code;
use lunaria_compiler::compile_source;

#[test]
fn removed_peripheral_features_rejected_at_checker_front_door() {
    let cases = [
        ("u64_ty", "pub fn main(x: u64) -> u64\n    return x\nend\n"),
        ("i32_ty", "pub fn main(x: i32) -> i32\n    return x\nend\n"),
        ("u8_ty", "pub fn main(x: u8) -> u8\n    return x\nend\n"),
        ("f32_ty", "pub fn main(x: f32) -> f32\n    return x\nend\n"),
        ("slice_ty", "pub fn main(x: []i64) -> i64\n    return 0\nend\n"),
        (
            "slice_expr",
            "pub fn main() -> i64\n    let a = [1, 2, 3]\n    let _ = a[0..2]\n    return 0\nend\n",
        ),
        (
            "for_loop",
            "pub fn main() -> i64\n    for i in 0..3 do\n        let _ = i\n    end\n    return 0\nend\n",
        ),
        (
            "enum_decl",
            "enum Color\n    Red\n    Blue\nend\npub fn main() -> i64\n    return 0\nend\n",
        ),
        (
            "match_expr",
            "pub fn main() -> i64\n    match 1\n        case 1 => return 1\n        case _ => return 0\n    end\nend\n",
        ),
        (
            "named_arg",
            "fn sub(a: i64, b: i64) -> i64\n    return a - b\nend\npub fn main() -> i64\n    return sub(b = 1, a = 2)\nend\n",
        ),
        (
            "method_recv",
            "struct Pt\n    x: i64\nend\nfn (p: Pt) get() -> i64\n    return p.x\nend\npub fn main() -> i64\n    return 0\nend\n",
        ),
        ("import_decl", "import std.fs\npub fn main() -> i64\n    return 0\nend\n"),
        ("cap_no_alloc", "@no_alloc\npub fn main() -> i64\n    return 0\nend\n"),
        ("cap_sandbox", "@sandbox\npub fn main() -> i64\n    return 0\nend\n"),
    ];
    for (name, src) in cases {
        assert_compile_err_code(name, src, "E3900");
    }
}

#[test]
fn recursive_value_struct_rejected() {
    assert_compile_err_code("recursive_struct", "struct Box\n next: ?Box\nend", "E3105");
}

#[test]
fn invalid_assignment_target_is_a_compile_error() {
    let src = "pub fn main() -> i64\n (1 + 2) = 4\n return 0\nend";
    let error = compile_source("assignment", src).expect_err("invalid target");
    assert!(error.to_json().unwrap().contains("unsupported assignment target"));
}

#[test]
fn unresolved_ident_field_and_incompatible_binop_diagnostics() {
    let err = compile_source("unresolved_ident", "pub fn main() -> i64\n    return nope\nend\n")
        .expect_err("unresolved identifier must fail");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E3011" && d.message.contains("nope")));

    let err = compile_source(
        "unresolved_field",
        "struct Pt\n    x: i64\nend\npub fn main() -> i64\n    let p = Pt{ x = 1 }\n    return p.missing\nend\n",
    )
    .expect_err("unresolved field must fail");
    assert!(
        err.diagnostics.items.iter().any(|d| d.code == "E3012" && d.message.contains("missing"))
    );

    assert_compile_err_code(
        "bad_binop",
        "pub fn main() -> i64\n    return 1 + \"a\"\nend\n",
        "E3013",
    );
}

#[test]
fn struct_slot_limit_and_expr_nesting_depth_rejected() {
    let mut big_fields = String::new();
    for i in 0..260 {
        big_fields.push_str(&format!("    f{i}: i64\n"));
    }
    let big_src =
        format!("struct Huge\n{big_fields}end\npub fn main() -> i64\n    return 0\nend\n");
    let err = compile_source("huge_struct", &big_src).expect_err(">255-slot struct must fail");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E4001" && d.message.contains("255")));

    let nested = format!("{}1{}", "(".repeat(520), ")".repeat(520));
    let nest_src = format!("pub fn main() -> i64\n    return {nested}\nend\n");
    assert_compile_err_code("deep_nesting", &nest_src, "E1063");
}

#[test]
fn const_reassign_and_field_mutation_rejected() {
    assert_compile_err_code(
        "const_reassign",
        "pub fn main() -> i64\n const X: i64 = 10\n X = 20\n return X\nend\n",
        "E3005",
    );
    assert_compile_err_code(
        "const_field_mutate",
        "struct Pt\n x: i64\nend\npub fn main() -> i64\n const p = Pt{ x = 1 }\n p.x = 2\n return p.x\nend\n",
        "E3005",
    );
}

#[test]
fn illegal_casts_rejected_at_compile_time() {
    for (name, src) in [
        ("str_to_i64", "pub fn main() -> i64\n return \"hi\" as i64\nend\n"),
        (
            "struct_to_i64",
            "struct S\n x: i64\nend\npub fn main() -> i64\n return S{ x = 1 } as i64\nend\n",
        ),
        ("i64_to_str", "pub fn main() -> str\n return 1 as str\nend\n"),
    ] {
        assert!(compile_source(name, src).is_err(), "{name} cast should be rejected");
    }
}

#[test]
fn host_fn_invalid_param_and_arity_rejected() {
    assert_compile_err_code(
        "bad_host_param",
        "struct Pair\n a: i64\n b: i64\nend\n@host\nfn take_pair(p: Pair) -> i64\n return 0\nend\npub fn main() -> i64\n return 0\nend\n",
        "E3015",
    );
    assert_compile_err_code(
        "bad_host_arity",
        "@host\nfn ping(x: i64) -> i64\n return 0\nend\npub fn main() -> i64\n return ping(1, 2)\nend\n",
        "E3002",
    );
}

#[test]
fn invalid_collection_indexing_and_literal_types_rejected() {
    for statement in ["let _ = a[false]", "a[0] = [3]", "let _ = [1, false]", "a[..] = a[..]"] {
        let src = format!("pub fn main() -> i64\n var a = [4, 7]\n {statement}\n return 0\nend");
        assert!(compile_source("bad_collection", &src).is_err(), "{statement}");
    }
}

#[test]
fn temporary_value_struct_field_assignment_rejected() {
    assert_compile_err_code(
        "temp_struct_call_field_assign",
        "struct Pt\n    x: i64\nend\nfn make_pt() -> Pt\n    return Pt { x = 1 }\nend\npub fn main() -> i64\n    make_pt().x = 2\n    return 0\nend\n",
        "E3005",
    );
    assert_compile_err_code(
        "temp_struct_lit_field_assign",
        "struct Pt\n    x: i64\nend\npub fn main() -> i64\n    Pt { x = 1 }.x = 2\n    return 0\nend\n",
        "E3005",
    );
}

#[test]
fn immutability_and_type_checks_rejected() {
    assert_compile_err_code(
        "let_reassign_rejected",
        "pub fn main() -> i64\n    let x = 1\n    x = 2\n    return x\nend\n",
        "E3005",
    );
    assert_compile_err_code(
        "param_reassign_rejected",
        "fn f(x: i64) -> i64\n    x = 2\n    return x\nend\npub fn main() -> i64\n    return f(1)\nend\n",
        "E3005",
    );
    assert_compile_err_code(
        "str_plus_assign_rejected",
        "pub fn main() -> i64\n    var s = \"a\"\n    s += \"b\"\n    return s.len\nend\n",
        "E3013",
    );
    assert_compile_err_code(
        "wrong_arg_type_rejected",
        "fn add1(x: i64) -> i64\n    return x + 1\nend\npub fn main() -> i64\n    return add1(\"bad\")\nend\n",
        "E3002",
    );
}

#[test]
fn missing_return_on_all_paths_rejected() {
    assert_compile_err_code(
        "missing_return_i64",
        "pub fn main() -> i64\n    let x = 1\nend\n",
        "E3018",
    );
    assert_compile_err_code(
        "missing_return_str",
        "fn greet(flag: bool) -> str\n    if flag then\n        return \"hi\"\n    end\nend\npub fn main() -> i64\n    return greet(true).len\nend\n",
        "E3018",
    );
    assert_compile_err_code(
        "missing_return_while",
        "fn loop_only(flag: bool) -> i64\n    while flag do\n        return 1\n    end\nend\npub fn main() -> i64\n    return loop_only(true)\nend\n",
        "E3018",
    );
}

#[test]
fn break_and_continue_outside_loop_rejected_in_checker() {
    assert_compile_err_code(
        "break_outside_loop",
        "pub fn main() -> i64\n    break\n    return 0\nend\n",
        "E3017",
    );
    assert_compile_err_code(
        "continue_outside_loop",
        "pub fn main() -> i64\n    continue\n    return 0\nend\n",
        "E3017",
    );
}

#[test]
fn duplicate_fn_param_and_struct_field_rejected() {
    assert_compile_err_code(
        "duplicate_fn",
        "fn dup() -> i64\n    return 1\nend\nfn dup() -> i64\n    return 2\nend\npub fn main() -> i64\n    return dup()\nend\n",
        "E3016",
    );
    assert_compile_err_code(
        "duplicate_param",
        "fn bad(x: i64, x: i64) -> i64\n    return x\nend\npub fn main() -> i64\n    return bad(1, 2)\nend\n",
        "E3016",
    );
    assert_compile_err_code(
        "duplicate_struct_field",
        "struct Pair\n    x: i64\n    x: i64\nend\npub fn main() -> i64\n    return 0\nend\n",
        "E3016",
    );
}
