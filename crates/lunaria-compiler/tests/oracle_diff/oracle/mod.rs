pub mod eval;
pub mod fmt;
pub mod value;

use std::collections::HashSet;

use lunaria_compiler::{
    CheckedProgram, CompileOptions, CompilerDiagnostics, ModuleResolver, Type, check_program,
    compile_source_with_options,
};
use lunaria_syntax::{AstArena, AstId, AstNode, CapabilityKind, Interner, Severity};
use lunaria_vm::{LBC_MAGIC, Module, Vm, VmStatus};

use eval::Interpreter;
pub use value::{OracleOutcome, TrapKind, Val};

/// Result of compiling and running a single source string on the Lunaria VM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmExec {
    pub status: VmStatus,
    pub r0: u64,
    pub arc_live: usize,
}

/// Non-panicking 3-way differential outcome (`Oracle` vs `optimize: false` vs `optimize: true`).
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum DiffOutcome {
    AgreeOk {
        val: Val,
        bits: u64,
    },
    AgreeTrap {
        oracle: TrapKind,
        vm: VmStatus,
    },
    Unsupported(String),
    OracleCompileError(String),
    VmCompileError {
        optimize: bool,
        error: String,
    },
    ArcLeak {
        optimize: bool,
        live_count: usize,
    },
    Mismatch {
        oracle: OracleOutcome,
        no_opt: VmExec,
        opt: VmExec,
        detail: String,
    },
}

/// Compiles and executes `src` on the VM without panicking.
pub fn run_vm(src: &str, optimize: bool) -> Result<VmExec, String> {
    let options = CompileOptions {
        optimize,
        ..CompileOptions::default()
    };
    let out = compile_source_with_options("test", src, options)
        .map_err(|e| e.to_json().unwrap_or_else(|_| "compile error".to_string()))?;
    if out.bytecode.len() < 4 || out.bytecode[0..4] != LBC_MAGIC.to_be_bytes() {
        return Err("invalid LBC magic header".to_string());
    }
    let decoded = Module::decode(&out.bytecode).map_err(|e| format!("LBC decode failed: {e:?}"))?;
    let mut vm = Vm::new(&decoded);
    let status = vm.run(0);
    let arc_live = vm.arc_live_count();
    let r0 = vm.reg(0).ok_or_else(|| "VM missing r0 register".to_string())?;
    Ok(VmExec {
        status,
        r0,
        arc_live,
    })
}

/// Runs the 3-way differential comparison (`Oracle` == `optimize: false` == `optimize: true`)
/// without panicking, suitable for both unit tests and fuzz/reduction loops.
pub fn diff_three_way(src: &str) -> DiffOutcome {
    let (oracle_outcome, ret_ty) = run_oracle_with_ret_type(src);
    match &oracle_outcome {
        OracleOutcome::Unsupported(msg) => return DiffOutcome::Unsupported(msg.clone()),
        OracleOutcome::CompileError(msg) => return DiffOutcome::OracleCompileError(msg.clone()),
        OracleOutcome::Ok(_) | OracleOutcome::Trap(_) => {}
    }

    let no_opt = match run_vm(src, false) {
        Ok(res) => res,
        Err(error) => {
            return DiffOutcome::VmCompileError {
                optimize: false,
                error,
            };
        }
    };
    let opt = match run_vm(src, true) {
        Ok(res) => res,
        Err(error) => {
            return DiffOutcome::VmCompileError {
                optimize: true,
                error,
            };
        }
    };

    if no_opt.status != VmStatus::Yielded && no_opt.arc_live != 0 {
        return DiffOutcome::ArcLeak {
            optimize: false,
            live_count: no_opt.arc_live,
        };
    }
    if opt.status != VmStatus::Yielded && opt.arc_live != 0 {
        return DiffOutcome::ArcLeak {
            optimize: true,
            live_count: opt.arc_live,
        };
    }

    match &oracle_outcome {
        OracleOutcome::Ok(val) => {
            if no_opt.status != VmStatus::Ok || opt.status != VmStatus::Ok {
                return DiffOutcome::Mismatch {
                    oracle: oracle_outcome,
                    no_opt,
                    opt,
                    detail: "oracle succeeded while VM trapped".to_string(),
                };
            }
            compare_ok_values(val, ret_ty.as_ref(), oracle_outcome.clone(), no_opt, opt)
        }
        OracleOutcome::Trap(trap) => {
            if !vm_status_matches_trap(no_opt.status, *trap)
                || !vm_status_matches_trap(opt.status, *trap)
                || no_opt.status != opt.status
            {
                return DiffOutcome::Mismatch {
                    detail: format!("trap mismatch (oracle={trap:?})"),
                    oracle: oracle_outcome,
                    no_opt,
                    opt,
                };
            }
            DiffOutcome::AgreeTrap {
                oracle: *trap,
                vm: no_opt.status,
            }
        }
        OracleOutcome::Unsupported(_) | OracleOutcome::CompileError(_) => unreachable!(),
    }
}

fn compare_ok_values(
    val: &Val,
    ret_ty: Option<&Type>,
    oracle: OracleOutcome,
    no_opt: VmExec,
    opt: VmExec,
) -> DiffOutcome {
    match ret_ty {
        Some(Type::F64 | Type::F32) => {
            let Val::F64(expected) = *val else {
                return DiffOutcome::Mismatch {
                    detail: format!("expected float return value, got {val:?}"),
                    oracle,
                    no_opt,
                    opt,
                };
            };
            let got_no_opt = f64::from_bits(no_opt.r0);
            let got_opt = f64::from_bits(opt.r0);
            let matches = if expected.is_nan() {
                got_no_opt.is_nan() && got_opt.is_nan()
            } else {
                no_opt.r0 == expected.to_bits() && opt.r0 == expected.to_bits()
            };
            if matches {
                DiffOutcome::AgreeOk {
                    val: val.clone(),
                    bits: no_opt.r0,
                }
            } else {
                DiffOutcome::Mismatch {
                    detail: format!(
                        "float mismatch: oracle={expected} ({:#x}), no_opt={got_no_opt} ({:#x}), opt={got_opt} ({:#x})",
                        expected.to_bits(),
                        no_opt.r0,
                        opt.r0
                    ),
                    oracle,
                    no_opt,
                    opt,
                }
            }
        }
        Some(Type::Unit) => {
            if matches!(val, Val::Unit) {
                DiffOutcome::AgreeOk {
                    val: val.clone(),
                    bits: 0,
                }
            } else {
                DiffOutcome::Mismatch {
                    detail: format!("expected unit return value, got {val:?}"),
                    oracle,
                    no_opt,
                    opt,
                }
            }
        }
        _ => {
            let Some(expected_bits) = val.to_vm_bits() else {
                return DiffOutcome::Mismatch {
                    detail: format!("non-scalar return {val:?}"),
                    oracle,
                    no_opt,
                    opt,
                };
            };
            if no_opt.r0 == expected_bits && opt.r0 == expected_bits {
                DiffOutcome::AgreeOk {
                    val: val.clone(),
                    bits: expected_bits,
                }
            } else {
                DiffOutcome::Mismatch {
                    detail: format!(
                        "value mismatch: oracle={expected_bits} ({val:?}), no_opt={}, opt={}",
                        no_opt.r0, opt.r0
                    ),
                    oracle,
                    no_opt,
                    opt,
                }
            }
        }
    }
}

fn vm_status_matches_trap(status: VmStatus, trap: TrapKind) -> bool {
    match status {
        VmStatus::Ok | VmStatus::Yielded | VmStatus::TrapOom => false,
        VmStatus::TrapOob => matches!(trap, TrapKind::TrapOob | TrapKind::TrapNull),
        VmStatus::TrapFuel => matches!(trap, TrapKind::Fuel | TrapKind::StackOverflow),
    }
}

/// Runs the standalone `[CORE]` AST oracle on a single-file `.luna` source string.
pub fn run_oracle(src: &str) -> OracleOutcome {
    run_oracle_with_ret_type(src).0
}

/// Runs the `[CORE]` AST oracle and returns the declared `main` return type when available.
pub fn run_oracle_with_ret_type(src: &str) -> (OracleOutcome, Option<Type>) {
    let parsed = lunaria_syntax::parse(src);
    if parsed.diagnostics.items.iter().any(|d| d.severity == Severity::Error) {
        return (OracleOutcome::CompileError(format!("{:?}", parsed.diagnostics.items)), None);
    }

    if let Err(reason) = validate_core_ast(&parsed.arena, &parsed.interner) {
        return (OracleOutcome::Unsupported(reason), None);
    }

    let mut diags = CompilerDiagnostics::new();
    let graph = ModuleResolver::resolve_source("test", src, &mut diags);
    if diags.has_errors() {
        return (OracleOutcome::CompileError(diags.to_json().unwrap_or_default()), None);
    }

    let checked = check_program(&graph, &mut diags);
    if diags.has_errors() {
        return (OracleOutcome::CompileError(diags.to_json().unwrap_or_default()), None);
    }

    if let Err(reason) = validate_core_checked(&checked) {
        return (OracleOutcome::Unsupported(reason), None);
    }

    let Some(main_id) = checked.find_entry_main(graph.entry) else {
        return (OracleOutcome::Unsupported("missing pub fn main()".to_string()), None);
    };
    let main_info = &checked.functions[main_id.0];
    if !main_info.is_pub || !main_info.params.is_empty() {
        return (
            OracleOutcome::Unsupported("entry point must be zero-arg pub fn main".to_string()),
            None,
        );
    }
    let ret_ty = main_info.ret.clone();

    let entry = graph.get(graph.entry);
    let mut interp = Interpreter::new(&entry.arena, &entry.interner, graph.entry, &checked);
    (interp.run_main(entry.root, main_id), Some(ret_ty))
}

fn validate_core_ast(arena: &AstArena, interner: &Interner) -> Result<(), String> {
    let mut stmt_positions: HashSet<AstId> = HashSet::new();
    for node in &arena.nodes {
        match node {
            AstNode::Block {
                stmts,
            } => stmt_positions.extend(arena.slice(*stmts).iter().copied()),
            AstNode::ExprStmt {
                expr,
            } => {
                stmt_positions.insert(*expr);
            }
            AstNode::If {
                then_branch,
                else_branch,
                ..
            } => {
                stmt_positions.insert(*then_branch);
                if let Some(eb) = else_branch {
                    stmt_positions.insert(*eb);
                }
            }
            AstNode::FnDecl {
                body,
                ..
            }
            | AstNode::While {
                body,
                ..
            }
            | AstNode::For {
                body,
                ..
            }
            | AstNode::MatchArm {
                body,
                ..
            } => {
                stmt_positions.insert(*body);
            }
            _ => {}
        }
    }

    for (idx, node) in arena.nodes.iter().enumerate() {
        let id = AstId(idx as u32);
        match node {
            AstNode::Import {
                ..
            } => return Err("import is outside [CORE]".into()),
            AstNode::InterfaceDecl {
                ..
            } => return Err("interface is outside [CORE]".into()),
            AstNode::Closure {
                ..
            } => return Err("closure is outside [CORE]".into()),
            AstNode::Try {
                ..
            } => return Err("try is outside [CORE]".into()),
            AstNode::Catch {
                ..
            } => return Err("catch is outside [CORE]".into()),
            AstNode::TypeResult {
                ..
            } => return Err("!T result type is outside [CORE]".into()),
            AstNode::TypeWeak {
                ..
            } => return Err("weak type is outside [CORE]".into()),
            AstNode::TypeFn {
                ..
            } => return Err("function type is outside [CORE]".into()),
            AstNode::TrailingBlock {
                ..
            } => return Err("trailing block is outside [CORE]".into()),
            AstNode::FullRange => return Err("full range '..' is outside [CORE]".into()),
            AstNode::FnDecl {
                is_inline: true,
                ..
            } => return Err("inline modifier is outside [CORE]".into()),
            AstNode::Param {
                default: Some(_),
                ..
            } => return Err("default parameter value is outside [CORE]".into()),
            AstNode::FieldDecl {
                default: Some(_),
                ..
            } => return Err("field default value is outside [CORE]".into()),
            AstNode::EnumVariant {
                payload,
                ..
            } if !payload.is_empty() => {
                return Err("enum payload is outside [CORE]".into());
            }
            AstNode::Break {
                value: Some(_),
            } => {
                return Err("valued break is outside [CORE]".into());
            }
            AstNode::MatchArm {
                guard: Some(_),
                ..
            } => {
                return Err("match guard is outside [CORE]".into());
            }
            AstNode::Call {
                trailing_block: Some(_),
                ..
            } => return Err("trailing block is outside [CORE]".into()),
            AstNode::Capability {
                kind: CapabilityKind::Custom(sym),
            } if interner.resolve(*sym) == "host" => {
                return Err("@host capability is outside [CORE]".into());
            }
            AstNode::If {
                ..
            }
            | AstNode::Match {
                ..
            } if !stmt_positions.contains(&id) => {
                return Err("if/match in expression position is outside [CORE]".into());
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_core_checked(checked: &CheckedProgram) -> Result<(), String> {
    if !checked.interfaces.is_empty() {
        return Err("interfaces are outside [CORE]".into());
    }
    for f in &checked.functions {
        if f.direct_host_io {
            return Err("@host IO function is outside [CORE]".into());
        }
    }
    for ty in checked.expr_types.values() {
        check_core_type(ty)?;
    }
    Ok(())
}

fn check_core_type(ty: &Type) -> Result<(), String> {
    match ty {
        Type::Result(_) => Err("!T result type is outside [CORE]".into()),
        Type::Weak(_) => Err("weak type is outside [CORE]".into()),
        Type::Interface(_) => Err("interface type is outside [CORE]".into()),
        Type::Fn {
            ..
        } => Err("function type is outside [CORE]".into()),
        Type::Rid | Type::BuiltinNamed(_) => Err(format!("host/builtin type outside [CORE]: {ty}")),
        Type::Optional(inner) | Type::Slice(inner) | Type::DynArray(inner) => {
            check_core_type(inner)
        }
        Type::Map(k, v) => {
            check_core_type(k)?;
            check_core_type(v)
        }
        _ => Ok(()),
    }
}

/// The intended terminal outcome of a generated CORE program.
#[derive(Clone, Copy, Debug)]
pub enum ExpectedOutcome {
    Ok,
    Trap(TrapKind),
}

impl ExpectedOutcome {
    pub fn matches(self, outcome: &DiffOutcome) -> bool {
        match (self, outcome) {
            (
                Self::Ok,
                DiffOutcome::AgreeOk {
                    ..
                },
            ) => true,
            (
                Self::Trap(expected),
                DiffOutcome::AgreeTrap {
                    oracle,
                    ..
                },
            ) => !matches!(oracle, TrapKind::Fuel | TrapKind::StackOverflow) && expected == *oracle,
            _ => false,
        }
    }
}
