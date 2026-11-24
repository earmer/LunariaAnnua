use lunaria_syntax::{
    AssignOp, AstNode, BinOp, CapabilityKind, Diagnostics, Interner, Lexer, Severity, TokenKind,
    UnaryOp, parse,
};

#[test]
fn lex_tokens_numbers_strings_comments_and_interning() {
    let src = br#"
        // line comment
        /* nested /* block */ comment */
        let foo = 42_000 + 0xFF + 0b1010 + 0o77 + 3.14e-2
        let s = "hello\nworld\t\"!"
        foo
    "#;
    let mut interner = Interner::new();
    let mut diags = Diagnostics::new();
    let mut lexer = Lexer::new(src, &mut interner);

    let mut kinds = Vec::new();
    loop {
        let tok = lexer.next_token(&mut diags);
        let is_eof = tok.kind == TokenKind::Eof;
        kinds.push(tok.kind);
        if is_eof {
            break;
        }
    }

    assert!(diags.is_empty(), "unexpected diagnostics: {:?}", diags.items);

    let foo_sym = interner.get("foo").expect("foo should be interned");
    let str_sym = interner.get("hello\nworld\t\"!").expect("unescaped string should be interned");

    assert_eq!(kinds[0], TokenKind::KwLet);
    assert_eq!(kinds[1], TokenKind::Ident(foo_sym));
    assert_eq!(kinds[2], TokenKind::Eq);
    assert_eq!(kinds[3], TokenKind::IntLit(42_000));
    assert_eq!(kinds[4], TokenKind::Plus);
    assert_eq!(kinds[5], TokenKind::IntLit(0xFF));
    assert_eq!(kinds[6], TokenKind::Plus);
    assert_eq!(kinds[7], TokenKind::IntLit(0b1010));
    assert_eq!(kinds[8], TokenKind::Plus);
    assert_eq!(kinds[9], TokenKind::IntLit(0o77));
    assert_eq!(kinds[10], TokenKind::Plus);
    assert_eq!(kinds[11], TokenKind::FloatLit(3.14e-2));
    assert_eq!(kinds[12], TokenKind::KwLet);
    assert_eq!(kinds[14], TokenKind::Eq);
    assert_eq!(kinds[15], TokenKind::StrLit(str_sym));
    // Second occurrence of `foo` shares the exact same 32-bit Symbol.
    assert_eq!(kinds[16], TokenKind::Ident(foo_sym));
    assert_eq!(kinds[17], TokenKind::Eof);
}

#[test]
fn parse_operator_precedence_and_associativity() {
    let res = parse("1 + 2 * 3 - 4 / 2");
    assert!(res.diagnostics.is_empty(), "{:?}", res.diagnostics);

    let AstNode::Module {
        items,
    } = res.arena.get(res.root)
    else {
        panic!("expected module");
    };
    let stmts = res.arena.slice(*items);
    assert_eq!(stmts.len(), 1);

    let AstNode::ExprStmt {
        expr,
    } = res.arena.get(stmts[0])
    else {
        panic!("expected expr stmt");
    };
    // ((1 + (2 * 3)) - (4 / 2))
    let AstNode::Binary {
        op: BinOp::Sub,
        lhs,
        rhs,
    } = res.arena.get(*expr)
    else {
        panic!("expected top-level Sub, got {:?}", res.arena.get(*expr));
    };
    assert!(matches!(
        res.arena.get(*lhs),
        AstNode::Binary {
            op: BinOp::Add,
            ..
        }
    ));
    assert!(matches!(
        res.arena.get(*rhs),
        AstNode::Binary {
            op: BinOp::Div,
            ..
        }
    ));
}

#[test]
fn parse_unary_and_logical_operators() {
    let res = parse("not a and -b == ~c || d != nil");
    assert!(res.diagnostics.is_empty(), "{:?}", res.diagnostics);

    let AstNode::Module {
        items,
    } = res.arena.get(res.root)
    else {
        panic!("expected module");
    };
    let AstNode::ExprStmt {
        expr,
    } = res.arena.get(res.arena.slice(*items)[0])
    else {
        panic!("expected expr stmt");
    };
    let AstNode::Binary {
        op: BinOp::Or,
        lhs,
        ..
    } = res.arena.get(*expr)
    else {
        panic!("expected Or");
    };
    let AstNode::Binary {
        op: BinOp::And,
        lhs: not_a,
        rhs: eq_node,
    } = res.arena.get(*lhs)
    else {
        panic!("expected And");
    };
    assert!(matches!(
        res.arena.get(*not_a),
        AstNode::Unary {
            op: UnaryOp::Not,
            ..
        }
    ));
    let AstNode::Binary {
        op: BinOp::Eq,
        lhs: neg_b,
        rhs: bitnot_c,
    } = res.arena.get(*eq_node)
    else {
        panic!("expected Eq");
    };
    assert!(matches!(
        res.arena.get(*neg_b),
        AstNode::Unary {
            op: UnaryOp::Neg,
            ..
        }
    ));
    assert!(matches!(
        res.arena.get(*bitnot_c),
        AstNode::Unary {
            op: UnaryOp::BitNot,
            ..
        }
    ));
}

#[test]
fn parse_struct_literal_and_map_literal_disambiguation() {
    let src = r#"
        let p = Point { x: 10, y: 20 }
        let m = { "a": 1, "b": 2 }
        let anon = { x: 1, y }
        let arr = [1, 2, 3]
    "#;
    let res = parse(src);
    assert!(res.diagnostics.is_empty(), "{:?}", res.diagnostics);

    let AstNode::Module {
        items,
    } = res.arena.get(res.root)
    else {
        panic!("expected module");
    };
    let stmts = res.arena.slice(*items);
    assert_eq!(stmts.len(), 4);

    let AstNode::VarDecl {
        init: Some(p_init),
        ..
    } = res.arena.get(stmts[0])
    else {
        panic!("expected var decl");
    };
    assert!(matches!(
        res.arena.get(*p_init),
        AstNode::StructLit {
            ty: Some(_),
            ..
        }
    ));

    let AstNode::VarDecl {
        init: Some(m_init),
        ..
    } = res.arena.get(stmts[1])
    else {
        panic!("expected var decl");
    };
    assert!(matches!(res.arena.get(*m_init), AstNode::MapLit { .. }));

    let AstNode::VarDecl {
        init: Some(a_init),
        ..
    } = res.arena.get(stmts[2])
    else {
        panic!("expected var decl");
    };
    assert!(matches!(
        res.arena.get(*a_init),
        AstNode::StructLit {
            ty: None,
            ..
        }
    ));

    let AstNode::VarDecl {
        init: Some(arr_init),
        ..
    } = res.arena.get(stmts[3])
    else {
        panic!("expected var decl");
    };
    assert!(matches!(res.arena.get(*arr_init), AstNode::ArrayLit { .. }));
}

#[test]
fn parse_all_types_slices_maps_optionals_results_weak() {
    let src = r#"
        let s: []f32 = []
        var d: [..]i32 = [1, 2]
        let m: [str]u64 = {}
        let opt: ?RID = nil
        let res_val: !i32 = 1
        let w: weak ?Node = nil
        let f: fn(i32, str) -> bool = |a, b| true
    "#;
    let res = parse(src);
    assert!(res.diagnostics.is_empty(), "{:?}", res.diagnostics);

    let AstNode::Module {
        items,
    } = res.arena.get(res.root)
    else {
        panic!("expected module");
    };
    let stmts = res.arena.slice(*items);
    assert_eq!(stmts.len(), 7);

    let types: Vec<_> = stmts
        .iter()
        .map(|&id| match res.arena.get(id) {
            AstNode::VarDecl {
                ty: Some(t),
                ..
            } => res.arena.get(*t),
            other => panic!("expected typed VarDecl, got {other:?}"),
        })
        .collect();

    assert!(matches!(types[0], AstNode::TypeSlice { .. }));
    assert!(matches!(types[1], AstNode::TypeDynArray { .. }));
    assert!(matches!(types[2], AstNode::TypeMap { .. }));
    assert!(matches!(types[3], AstNode::TypeOptional { .. }));
    assert!(matches!(types[4], AstNode::TypeResult { .. }));
    match types[5] {
        AstNode::TypeWeak {
            inner,
        } => {
            assert!(matches!(res.arena.get(*inner), AstNode::TypeOptional { .. }));
        }
        other => panic!("expected TypeWeak, got {other:?}"),
    }
    assert!(matches!(types[6], AstNode::TypeFn { .. }));
}

#[test]
fn parse_structs_ref_structs_enums_and_capabilities() {
    let src = r#"
        import std.ui
        import std.gfx as gfx
        import "local/theme.luna" as theme

        pub struct Vec2 {
            x: f32,
            y: f32,
        }

        @sandbox
        pub ref struct Node do
            pub id: u64
            parent: weak ?Node
            children: [..]Node
        end

        pub enum Lod {
            Dot,
            Capsule(str),
            Workbench(i32, i32),
        }

        @no_alloc
        @readonly_append
        @transactional
        pub inline fn step(dt: f32, pos: Vec2) -> !Vec2 do
            return pos
        end
    "#;
    let res = parse(src);
    assert!(res.diagnostics.is_empty(), "{:?}", res.diagnostics);

    let AstNode::Module {
        items,
    } = res.arena.get(res.root)
    else {
        panic!("expected module");
    };
    let items = res.arena.slice(*items);
    assert_eq!(items.len(), 7);

    assert!(matches!(
        res.arena.get(items[0]),
        AstNode::Import {
            path_str: None,
            alias: None,
            ..
        }
    ));
    assert!(matches!(
        res.arena.get(items[1]),
        AstNode::Import {
            path_str: None,
            alias: Some(_),
            ..
        }
    ));
    assert!(matches!(
        res.arena.get(items[2]),
        AstNode::Import {
            path_str: Some(_),
            alias: Some(_),
            ..
        }
    ));
    assert!(matches!(
        res.arena.get(items[3]),
        AstNode::StructDecl {
            is_pub: true,
            is_ref: false,
            ..
        }
    ));
    assert!(matches!(
        res.arena.get(items[4]),
        AstNode::StructDecl {
            is_pub: true,
            is_ref: true,
            ..
        }
    ));
    assert!(matches!(
        res.arena.get(items[5]),
        AstNode::EnumDecl {
            is_pub: true,
            ..
        }
    ));

    let AstNode::FnDecl {
        is_pub: true,
        is_inline: true,
        caps,
        ..
    } = res.arena.get(items[6])
    else {
        panic!("expected FnDecl");
    };
    let cap_kinds: Vec<_> = res
        .arena
        .slice(*caps)
        .iter()
        .map(|&id| match res.arena.get(id) {
            AstNode::Capability {
                kind,
            } => *kind,
            other => panic!("expected Capability, got {other:?}"),
        })
        .collect();
    assert_eq!(
        cap_kinds,
        vec![
            CapabilityKind::NoAlloc,
            CapabilityKind::ReadonlyAppend,
            CapabilityKind::Transactional,
        ]
    );
}

#[test]
fn parse_control_flow_match_try_catch_and_closures() {
    let src = r#"
        fn demo(w: weak ?Node) -> !i32 do
            if w |node| then
                let x = try load(node) catch |err| 0
                var i = 0
                while i < 10 do
                    i += 1
                end
                for idx, item in items do
                    if idx == 3 then
                        continue
                    elif idx == 8 then
                        break
                    else
                        let f = fn(v: i32) -> i32 do
                            return v + 1
                        end
                        let g = || 42
                    end
                end
                match x do
                    0 => return 0,
                    n if n > 10 => do
                        return n
                    end,
                    _ => return -1,
                end
            else
                return 0
            end
        end
    "#;
    let res = parse(src);
    assert!(res.diagnostics.is_empty(), "{:?}", res.diagnostics);

    let AstNode::Module {
        items,
    } = res.arena.get(res.root)
    else {
        panic!("expected module");
    };
    assert_eq!(res.arena.slice(*items).len(), 1);
    assert!(res.arena.nodes.iter().any(|n| matches!(
        n,
        AstNode::Assign {
            op: AssignOp::AddAssign,
            ..
        }
    )));
    assert!(res.arena.nodes.iter().any(|n| matches!(
        n,
        AstNode::If {
            capture: Some(_),
            ..
        }
    )));
    assert!(res.arena.nodes.iter().any(|n| matches!(n, AstNode::Try { .. })));
    assert!(res.arena.nodes.iter().any(|n| matches!(
        n,
        AstNode::Catch {
            binding: Some(_),
            ..
        }
    )));
    assert!(res.arena.nodes.iter().any(|n| matches!(n, AstNode::Match { .. })));
    assert!(res.arena.nodes.iter().any(|n| matches!(
        n,
        AstNode::For {
            index: Some(_),
            ..
        }
    )));
}

#[test]
fn parse_declarative_ui_trailing_do_blocks() {
    let src = r#"
        fn render() do
            Row(gap = 8).size(320, 200).pad(16) do
                Column(align = "center") do
                    Text("Lunaria")
                end
            end
        end
    "#;
    let res = parse(src);
    assert!(res.diagnostics.is_empty(), "{:?}", res.diagnostics);

    let trailing_count =
        res.arena.nodes.iter().filter(|n| matches!(n, AstNode::TrailingBlock { .. })).count();
    assert_eq!(trailing_count, 2);

    let named_args = res
        .arena
        .nodes
        .iter()
        .filter(|n| {
            matches!(
                n,
                AstNode::CallArg {
                    name: Some(_),
                    ..
                }
            )
        })
        .count();
    assert_eq!(named_args, 2);
}

#[test]
fn error_recovery_and_compact_json_diagnostics() {
    let src = r#"
        let = 1
        fn broken(a: ) do
            let ok = 42
        end
        let s = "unterminated
    "#;
    let res = parse(src);
    assert!(res.diagnostics.has_errors());
    assert!(
        res.diagnostics.len() >= 3,
        "expected multiple recovered errors, got {:?}",
        res.diagnostics.items
    );

    let json = res.diagnostics.to_json().expect("diagnostics should serialize to JSON");
    let roundtrip: Diagnostics =
        serde_json::from_str(&json).expect("diagnostics JSON should deserialize cleanly");
    assert_eq!(roundtrip, res.diagnostics);
    assert_eq!(roundtrip.items[0].severity, Severity::Error);
    assert!(roundtrip.items[0].line >= 2);
    assert!(roundtrip.items[0].column >= 1);
}
