use lunaria_syntax::{
    AssignOp, AstArena, AstId, AstNode, BinOp, CapabilityKind, Diagnostics, Interner, Lexer,
    ParseResult, Severity, TokenKind, UnaryOp, parse,
};

fn parse_ok(src: &str) -> ParseResult {
    let res = parse(src);
    assert!(res.diagnostics.is_empty(), "unexpected diagnostics: {:?}", res.diagnostics.items);
    res
}

fn module_items(res: &ParseResult) -> &[AstId] {
    let AstNode::Module {
        items,
    } = res.arena.get(res.root)
    else {
        panic!("expected Module");
    };
    res.arena.slice(*items)
}

fn single_expr(arena: &AstArena, id: AstId) -> &AstNode {
    let AstNode::ExprStmt {
        expr,
    } = arena.get(id)
    else {
        panic!("expected ExprStmt");
    };
    arena.get(*expr)
}

fn count_nodes(res: &ParseResult, pred: impl Fn(&AstNode) -> bool) -> usize {
    res.arena.nodes.iter().filter(|n| pred(n)).count()
}

#[test]
fn lex_tokens_numbers_strings_comments_and_interning() {
    let src = br#"
        -- lunaria line comment
        // slash line comment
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
        let done = tok.kind == TokenKind::Eof;
        kinds.push(tok.kind);
        if done {
            break;
        }
    }
    assert!(diags.is_empty(), "unexpected diagnostics: {:?}", diags.items);
    let foo = interner.get("foo").expect("foo should be interned");
    let lit = interner.get("hello\nworld\t\"!").expect("unescaped string should be interned");
    assert_eq!(kinds.len(), 18);
    assert_eq!(kinds[0], TokenKind::KwLet);
    assert_eq!(kinds[1], TokenKind::Ident(foo));
    assert_eq!(kinds[3], TokenKind::IntLit(42_000));
    assert_eq!(kinds[5], TokenKind::IntLit(0xFF));
    assert_eq!(kinds[7], TokenKind::IntLit(0b1010));
    assert_eq!(kinds[9], TokenKind::IntLit(0o77));
    assert_eq!(kinds[11], TokenKind::FloatLit(3.14e-2));
    assert_eq!(kinds[15], TokenKind::StrLit(lit));
    assert_eq!(kinds[16], TokenKind::Ident(foo));
    assert_eq!(kinds[17], TokenKind::Eof);
}

#[test]
fn parse_operator_precedence_and_associativity() {
    let res = parse_ok("1 + 2 * 3 - 4 / 2");
    let stmts = module_items(&res);
    let AstNode::Binary {
        op: BinOp::Sub,
        lhs,
        rhs,
    } = single_expr(&res.arena, stmts[0])
    else {
        panic!("expected Sub");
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
    let res = parse_ok("not a and -b == ~c || d != nil");
    let AstNode::Binary {
        op: BinOp::Or,
        lhs,
        ..
    } = single_expr(&res.arena, module_items(&res)[0])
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
    let res = parse_ok(
        "let p = Point{ x = 10, y = 20 }\nlet m = { \"a\" = 1, \"b\" = 2, }\nlet anon = { x = 1, y }\nlet arr = [1, 2, 3]",
    );
    let stmts = module_items(&res);
    let inits: Vec<_> = stmts
        .iter()
        .map(|&id| match res.arena.get(id) {
            AstNode::VarDecl {
                init: Some(i),
                ..
            } => res.arena.get(*i),
            other => panic!("expected VarDecl, got {other:?}"),
        })
        .collect();
    assert!(matches!(
        inits[0],
        AstNode::StructLit {
            ty: Some(_),
            ..
        }
    ));
    assert!(matches!(inits[1], AstNode::MapLit { .. }));
    assert!(matches!(
        inits[2],
        AstNode::StructLit {
            ty: None,
            ..
        }
    ));
    assert!(matches!(inits[3], AstNode::ArrayLit { .. }));
}

#[test]
fn parse_all_types_slices_maps_optionals_results_weak() {
    let res = parse_ok(
        "let s: []f32 = []\nvar d: [..]i32 = [1, 2]\nlet m: [str]u64 = {}\nlet opt: ?RID = nil\nlet res_val: !i32 = 1\nlet w: weak ?Node = nil\nlet f: fn(i32, str) -> bool = |a, b| true",
    );
    let types: Vec<_> = module_items(&res)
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
    assert!(matches!(
        types[5],
        AstNode::TypeWeak { inner } if matches!(res.arena.get(*inner), AstNode::TypeOptional { .. })
    ));
    assert!(matches!(types[6], AstNode::TypeFn { .. }));
}

#[test]
fn parse_structs_ref_structs_enums_interfaces_and_capabilities() {
    let res = parse_ok(
        r#"
        import std.ui
        import std.gfx as gfx
        import "local/theme.luna" as theme
        pub struct Vec2 x: f32, y: f32 end
        @sandbox pub ref struct Node pub id: u64, parent: weak ?Node, children: [..]Node end
        pub enum Lod Dot, Capsule(str), Workbench(i32, i32) end
        pub interface Drawable fn draw(dt: f32) -> !ui.SlotNode end
        @no_alloc @readonly_append @transactional
        pub inline fn step(dt: f32, pos: Vec2) -> !Vec2 return pos end
        "#,
    );
    let items = module_items(&res);
    assert_eq!(items.len(), 8);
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
    assert!(matches!(
        res.arena.get(items[6]),
        AstNode::InterfaceDecl {
            is_pub: true,
            ..
        }
    ));
    let AstNode::FnDecl {
        is_pub: true,
        is_inline: true,
        receiver: None,
        caps,
        ..
    } = res.arena.get(items[7])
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
            CapabilityKind::Transactional
        ]
    );
}

#[test]
fn parse_control_flow_match_try_catch_and_closures() {
    let res = parse_ok(
        r#"
        fn demo(w: weak ?Node) -> !i32
            if w |node| then
                let x = try load(node) catch |err| do return 0 end
                var i = 0
                while i < 10 do i += 1 end
                for idx, item in items do
                    if idx == 3 then continue
                    elif idx == 8 then break
                    else
                        let f = fn(v: i32) -> i32 return v + 1 end
                        let g = || 42
                    end
                end
                match x
                    case 0 => return 0
                    case n if n > 10 => return n
                    case _ => return -1
                end
            else
                return 0
            end
        end
        "#,
    );
    assert_eq!(module_items(&res).len(), 1);
    assert!(
        count_nodes(&res, |n| matches!(
            n,
            AstNode::Assign {
                op: AssignOp::AddAssign,
                ..
            }
        )) >= 1
    );
    assert!(
        count_nodes(&res, |n| matches!(
            n,
            AstNode::If {
                capture: Some(_),
                ..
            }
        )) >= 1
    );
    assert!(count_nodes(&res, |n| matches!(n, AstNode::Try { .. })) >= 1);
    assert!(
        count_nodes(&res, |n| matches!(
            n,
            AstNode::Catch {
                binding: Some(_),
                ..
            }
        )) >= 1
    );
    assert!(count_nodes(&res, |n| matches!(n, AstNode::Match { .. })) >= 1);
    assert!(
        count_nodes(&res, |n| matches!(
            n,
            AstNode::For {
                index: Some(_),
                ..
            }
        )) >= 1
    );
}

#[test]
fn parse_declarative_ui_trailing_do_blocks() {
    let res = parse_ok(
        "fn render()\n Row(gap = 8).size(320, 200).pad(16) do\n Column(align = \"center\") do\n Text(\"Lunaria\")\n end\n end\nend",
    );
    assert_eq!(count_nodes(&res, |n| matches!(n, AstNode::TrailingBlock { .. })), 2);
    assert_eq!(
        count_nodes(&res, |n| matches!(
            n,
            AstNode::CallArg {
                name: Some(_),
                ..
            }
        )),
        2
    );
}

#[test]
fn error_recovery_and_compact_json_diagnostics() {
    let res = parse("let = 1\nfn broken(a: )\n let ok = 42\nend\nlet s = \"unterminated\n");
    assert!(res.diagnostics.has_errors());
    assert!(res.diagnostics.len() >= 3, "got {:?}", res.diagnostics.items);
    let json = res.diagnostics.to_json().expect("diagnostics JSON");
    let roundtrip: Diagnostics = serde_json::from_str(&json).expect("JSON roundtrip");
    assert_eq!(roundtrip, res.diagnostics);
    assert_eq!(roundtrip.items[0].severity, Severity::Error);
    assert!(roundtrip.items[0].line >= 1 && roundtrip.items[0].column >= 1);
}

#[test]
fn reject_braces_for_blocks_and_declarations() {
    for src in [
        "struct Bad { x: i32 }",
        "enum Bad { A, B }",
        "interface Bad { fn f() }",
        "fn bad() { return 1 }",
        "fn bad_catch() let x = try f() catch |e| { return 0 } end",
        "fn bad_match(x: i32) match x { case 0 => return 0 } end",
    ] {
        assert!(parse(src).diagnostics.has_errors(), "expected error for: {src}");
    }
}

#[test]
fn parse_canonical_sandbox_panel_view_zero_diagnostics() {
    let res = parse_ok(
        r#"
        import std.ui
        import std.gfx
        struct HaloUniforms time: f32, center: Vec2 end
        enum LoadState Idle, Loading(f32), Ready(gfx.Image) end
        fn (panel: SandboxPanel) view(dt: f32) -> !ui.SlotNode
            panel.elapsed += dt
            let img = try panel.fetch_avatar() catch |err| do
                log.warn("avatar failed", err)
                return ui.Text("Offline")
            end
            let uniforms = HaloUniforms{ time = panel.elapsed, center = Vec2{ x = 100.0, y = 200.0 } }
            let quick_tags = ["cyber", "neon", "rain"]
            return ui.Portal(mode = .CloudPopup).shader(panel.halo_shader, uniforms) do
                ui.Column(gap = 12) do
                    match panel.state
                        case .Idle => ui.Text("Idle")
                        case .Loading(progress) => ui.ProgressBar(progress, 200, 8)
                        case .Ready(img) => ui.Image(img, fit = .Cover)
                    end
                    ui.Row(gap = 8) do
                        for tag in quick_tags do ui.Chip(tag) end
                    end
                end
            end
        end
        "#,
    );
    let items = module_items(&res);
    assert_eq!(items.len(), 5);
    assert!(matches!(res.arena.get(items[0]), AstNode::Import { .. }));
    assert!(matches!(res.arena.get(items[1]), AstNode::Import { .. }));
    assert!(matches!(res.arena.get(items[2]), AstNode::StructDecl { .. }));
    assert!(matches!(res.arena.get(items[3]), AstNode::EnumDecl { .. }));
    assert!(matches!(
        res.arena.get(items[4]),
        AstNode::FnDecl {
            receiver: Some(_),
            ret_type: Some(_),
            ..
        }
    ));
    assert_eq!(count_nodes(&res, |n| matches!(n, AstNode::EnumShorthand { .. })), 5);
    assert_eq!(count_nodes(&res, |n| matches!(n, AstNode::StructLit { .. })), 2);
    assert_eq!(count_nodes(&res, |n| matches!(n, AstNode::TrailingBlock { .. })), 3);
}

#[test]
fn parse_else_with_nested_if_and_trailing_stmts() {
    let res = parse_ok(
        r#"
        fn check(a: bool, b: bool) -> i64
            var out = 0
            if a then
                out = 1
            else
                if b then
                    out = 2
                end
                out += 10
            end
            return out
        end
        "#,
    );
    assert_eq!(count_nodes(&res, |n| matches!(n, AstNode::If { .. })), 2);
    assert_eq!(count_nodes(&res, |n| matches!(n, AstNode::Assign { .. })), 3);
}

#[test]
fn same_line_else_if_reports_error_at_the_if_span() {
    let src = "fn f(a: bool, b: bool)\n if a then\n  return\n else if b then\n  return\n end\nend\nfn g()\n return\nend\n";
    let res = parse(src);
    let errors: Vec<_> = res.diagnostics.items.iter().filter(|d| d.code == "E1068").collect();
    assert_eq!(errors.len(), 1, "expected one E1068, got: {:?}", res.diagnostics.items);
    let if_at = src.find("if b").expect("source contains the nested condition") as u32;
    assert_eq!(errors[0].span.start, if_at, "diagnostic must point at the `if` token");
    assert_eq!(errors[0].span.end, if_at + 2);
    assert!(
        !res.diagnostics.items.iter().any(|d| d.code == "E1027"),
        "recovery must chain the branch instead of also demanding a second `end`: {:?}",
        res.diagnostics.items
    );
}

#[test]
fn nested_else_if_on_new_line_parses_without_leaking_a_hint() {
    let src = "fn f(a: bool, b: bool)\n if a then\n  return\n else\n  if b then\n   return\n  end\n end\nend\nfn g()\n return\n";
    let res = parse(src);
    assert!(
        !res.diagnostics.items.iter().any(|d| d.code == "E1068"),
        "newline `else` + `if` is a nested statement, not `elseif`: {:?}",
        res.diagnostics.items
    );
    let e1027: Vec<_> = res.diagnostics.items.iter().filter(|d| d.code == "E1027").collect();
    assert_eq!(
        e1027.len(),
        1,
        "expected exactly the later missing `end`: {:?}",
        res.diagnostics.items
    );
    assert!(
        !e1027[0].message.contains("elseif"),
        "an earlier nested `else if` must not tint a later diagnostic: {:?}",
        e1027[0]
    );
}

#[test]
fn parse_return_newline_disambiguation() {
    let res = parse_ok(
        r#"
        fn f(a: bool) -> i64
            if a then
                return
                -1
            end
            return -1
        end
        "#,
    );
    let mut bare_returns = 0usize;
    let mut value_returns = 0usize;
    for i in 0..res.arena.len() {
        if let AstNode::Return {
            value,
        } = *res.arena.get(AstId(i as u32))
        {
            if value.is_some() {
                value_returns += 1;
            } else {
                bare_returns += 1;
            }
        }
    }
    assert_eq!(bare_returns, 1);
    assert_eq!(value_returns, 1);
}
