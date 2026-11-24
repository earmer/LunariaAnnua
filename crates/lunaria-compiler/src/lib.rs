//! Lunaria compiler: multi-file module resolver, static type checker, Arena POD isolation,
//! transitive call-graph capability guards, ARC pass integration, Luau-style register allocator,
//! and `.lbc` bytecode code generator.

pub mod arc_lower;
pub mod checker;
pub mod codegen;
pub mod diagnostic;
pub mod regalloc;
pub mod resolver;
pub mod types;

use std::path::Path;

use lunaria_vm::Module;

pub use arc_lower::{FunctionArcResult, run_arc_for_program};
pub use checker::{CheckedProgram, EnumInfo, FieldInfo, FnId, FnInfo, StructInfo, check_program};
pub use codegen::generate_module;
pub use diagnostic::{CompilerDiagnostic, CompilerDiagnostics};
pub use regalloc::{RegAllocator, RegScope};
pub use resolver::{LoadedModule, ModuleGraph, ModuleResolver};
pub use types::{ModuleId, StructKind, Type, TypeDefId};

/// Complete output of a successful compilation.
#[derive(Debug)]
pub struct CompileOutput {
    pub graph: ModuleGraph,
    pub checked: CheckedProgram,
    pub arc_results: Vec<FunctionArcResult>,
    pub module: Module,
    pub bytecode: Vec<u8>,
    pub diagnostics: CompilerDiagnostics,
}

/// Error returned when compilation fails with diagnostics or I/O errors.
#[derive(Debug)]
pub struct CompileError {
    pub diagnostics: CompilerDiagnostics,
}

impl CompileError {
    /// Serializes all error diagnostics to compact JSON.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        self.diagnostics.to_json()
    }
}

/// Compiles an in-memory `.luna` source string end-to-end into a `lunaria_vm::Module` and `.lbc` bytes.
pub fn compile_source(name: &str, source: &str) -> Result<CompileOutput, CompileError> {
    let mut diags = CompilerDiagnostics::new();
    let graph = ModuleResolver::resolve_source(name, source, &mut diags);
    compile_graph(graph, diags)
}

/// Compiles a `.luna` entry file and all its transitive `import` dependencies on disk.
pub fn compile_file(entry_path: &Path) -> Result<CompileOutput, CompileError> {
    let mut diags = CompilerDiagnostics::new();
    let graph = match ModuleResolver::resolve_file(entry_path, &mut diags) {
        Ok(g) => g,
        Err(msg) => {
            diags.error(
                entry_path.to_string_lossy(),
                b"",
                "E2000",
                msg,
                lunaria_syntax::Span::new(0, 0),
            );
            return Err(CompileError {
                diagnostics: diags,
            });
        }
    };
    compile_graph(graph, diags)
}

fn compile_graph(
    graph: ModuleGraph,
    mut diags: CompilerDiagnostics,
) -> Result<CompileOutput, CompileError> {
    if diags.has_errors() {
        return Err(CompileError {
            diagnostics: diags,
        });
    }

    let checked = check_program(&graph, &mut diags);
    if diags.has_errors() {
        return Err(CompileError {
            diagnostics: diags,
        });
    }

    let arc_results = run_arc_for_program(&graph, &checked);

    let module = match generate_module(&graph, &checked) {
        Ok(m) => m,
        Err(msg) => {
            diags.error(
                &graph.get(graph.entry).path,
                b"",
                "E4001",
                msg,
                lunaria_syntax::Span::new(0, 0),
            );
            return Err(CompileError {
                diagnostics: diags,
            });
        }
    };

    let bytecode = module.encode();
    Ok(CompileOutput {
        graph,
        checked,
        arc_results,
        module,
        bytecode,
        diagnostics: diags,
    })
}
