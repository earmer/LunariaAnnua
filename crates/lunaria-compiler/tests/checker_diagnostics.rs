//! Pure frontend checker and lowering diagnostic tests (zero VM execution).

mod common;

use common::assert_compile_err_code;
use lunaria_compiler::compile_source;

#[test]
fn negative_capability_no_alloc_direct_and_transitive() {
    assert_compile_err_code(
        "no_alloc_direct",
        r#"
@no_alloc
fn bad_drag_alloc() -> [..]i64
    return [1, 2, 3]
end
"#,
        "E3201",
    );
    assert_compile_err_code(
        "no_alloc_trans",
        r#"
ref struct Node
    id: i64
end
fn make_node() -> Node
    return Node{ id = 1 }
end
@no_alloc
fn fast_path() -> Node
    return make_node()
end
"#,
        "E3201",
    );
}

#[test]
fn negative_capability_readonly_append_and_sandbox_io() {
    assert_compile_err_code(
        "ro_mut",
        r#"
@transactional
fn commit_counter(current: i64, delta: i64) -> i64
    return current + delta
end
@readonly_append
fn bad_idle_mutate() -> i64
    return commit_counter(1, 2)
end
"#,
        "E3202",
    );

    let err = compile_source(
        "sandbox_io",
        r#"
import std.fs
fn helper() -> str
    return fs.read_text("secret.txt")
end
@sandbox
fn untrusted() -> str
    return helper()
end
"#,
    )
    .expect_err("sandbox_io");
    assert!(err.diagnostics.items.iter().any(|d| d.code == "E3203"));
    let json = err.to_json().expect("json serialization");
    assert!(json.contains("\"code\":\"E3203\""));
    assert!(json.contains("\"file\":\"<memory>\""));
}

#[test]
fn arena_pod_and_escape_rules() {
    assert_compile_err_code(
        "arena_arc",
        "@arena\nstruct BadArenaNode\n    items: [..]i64\nend\n",
        "E3101",
    );
    assert_compile_err_code(
        "arena_escape",
        "@arena\nstruct TempNode\n    id: u64\nend\nref struct PersistentHolder\n    leaked: TempNode\nend\n",
        "E3102",
    );
    assert_compile_err_code(
        "arena_alloc_ref",
        "ref struct HeapObj\n    v: i64\nend\nfn bad()\n    let o = HeapObj{ v = 1 }\n    let _ = arena_alloc(o)\nend\n",
        "E3103",
    );
}

#[test]
fn collection_defaults_and_nested_arena_payloads_rejected() {
    for (code, src) in [
        ("E3201", "@no_alloc\npub fn main() -> i64\n var a: [..]i64\n return a.len\nend"),
        ("E3101", "struct Box\n a: [..]i64\nend\narena struct Draw\n box: Box\nend"),
        ("E3101", "arena struct Draw\n view: []i64\nend"),
        (
            "E3102",
            "arena struct Draw\n n: i64\nend\nstruct Box\n a: Draw\nend\nref struct Persistent\n box: Box\nend",
        ),
        (
            "E3103",
            "struct Box\n a: [..]i64\nend\npub fn main()\n let _ = arena_alloc(Box{ a = [1] })\nend",
        ),
        ("E3105", "struct Box\n next: ?Box\nend"),
    ] {
        assert_compile_err_code("allocation_rules", src, code);
    }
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
fn fstring_compile_time_spec_validation_rejects_invalid() {
    for (idx, src) in [
        "pub fn main() -> str\n    let s = \"hi\"\n    return f\"{s:.2}\"\nend\n",
        "pub fn main() -> str\n    let x = 3.14\n    return f\"{x:x}\"\nend\n",
        "pub fn main() -> str\n    let n = 42\n    return f\"{n:#}\"\nend\n",
        "pub fn main() -> str\n    let s = \"hi\"\n    return f\"{s:05}\"\nend\n",
        "struct Pt\n    x: i64\nend\npub fn main() -> str\n    let p = Pt { x = 1 }\n    return f\"{p}\"\nend\n",
    ]
    .iter()
    .enumerate()
    {
        assert_compile_err_code(&format!("fstring_invalid_spec_{idx}"), src, "E3014");
    }
}

#[test]
fn invalid_collection_indexing_and_literal_types_rejected() {
    for statement in ["let _ = a[false]", "a[0] = [3]", "let _ = [1, false]", "a[..] = a[..]"] {
        let src = format!("pub fn main() -> i64\n var a = [4, 7]\n {statement}\n return 0\nend");
        assert!(compile_source("bad_collection", &src).is_err(), "{statement}");
    }
}

#[test]
fn duplicate_and_unknown_named_arguments_rejected() {
    let dup = compile_source(
        "dup_named_arg",
        "fn sub(a: i64, b: i64) -> i64\n    return a - b\nend\npub fn main() -> i64\n    return sub(a = 1, a = 2)\nend\n",
    )
    .expect_err("duplicate named argument must fail");
    assert!(
        dup.diagnostics
            .items
            .iter()
            .any(|d| d.code == "E3002" && d.message.contains("duplicate argument"))
    );

    let unknown = compile_source(
        "unknown_named_arg",
        "fn sub(a: i64, b: i64) -> i64\n    return a - b\nend\npub fn main() -> i64\n    return sub(a = 1, z = 2)\nend\n",
    )
    .expect_err("unknown named argument must fail");
    assert!(
        unknown
            .diagnostics
            .items
            .iter()
            .any(|d| d.code == "E3002" && d.message.contains("unknown parameter name `z`"))
    );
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
