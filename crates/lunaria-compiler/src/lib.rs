//! Lunaria compiler: multi-file module resolver, static type checker, Arena POD isolation,
//! transitive call-graph capability guards, ARC pass integration, Luau-style register allocator,
//! and `.lbc` bytecode code generator.

pub mod checker;
pub mod diagnostic;
pub mod ir;
pub mod resolver;
pub mod types;

use std::path::Path;

use lunaria_vm::Module;

pub use checker::{CheckedProgram, EnumInfo, FieldInfo, FnId, FnInfo, StructInfo, check_program};
pub use diagnostic::{CompilerDiagnostic, CompilerDiagnostics};
pub use ir::generate_module;
pub use lunaria_syntax::Severity;
pub use resolver::{LoadedModule, ModuleGraph, ModuleResolver};
pub use types::{ModuleId, StructKind, Type, TypeDefId};

/// Complete output of a successful compilation.
#[derive(Debug)]
pub struct CompileOutput {
    pub graph: ModuleGraph,
    pub checked: CheckedProgram,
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

/// Options controlling compilation and `.lbc` emission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompileOptions {
    /// When `true`, omits `.lbc` debug metadata (`files`, `func_names`, `line_table`).
    pub strip_debug: bool,
    /// When `true`, runs leaf-call inlining and the SROA/LICM/BCE/BranchCmp-fusion passes.
    /// Mandatory passes (predecessor recomputation, ARC elision, regalloc, emission) always run.
    pub optimize: bool,
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            strip_debug: false,
            optimize: true,
        }
    }
}

/// Compiles an in-memory `.luna` source string end-to-end into a `lunaria_vm::Module` and `.lbc` bytes.
pub fn compile_source(name: &str, source: &str) -> Result<CompileOutput, CompileError> {
    compile_source_with_options(name, source, CompileOptions::default())
}

/// Compiles an in-memory `.luna` source string with explicit [`CompileOptions`].
pub fn compile_source_with_options(
    name: &str,
    source: &str,
    options: CompileOptions,
) -> Result<CompileOutput, CompileError> {
    let mut diags = CompilerDiagnostics::new();
    let graph = ModuleResolver::resolve_source(name, source, &mut diags);
    compile_graph(graph, diags, options)
}

/// Compiles a `.luna` entry file and all its transitive `import` dependencies on disk.
pub fn compile_file(entry_path: &Path) -> Result<CompileOutput, CompileError> {
    compile_file_with_options(entry_path, CompileOptions::default())
}

/// Compiles a `.luna` entry file and all its transitive `import` dependencies with explicit [`CompileOptions`].
pub fn compile_file_with_options(
    entry_path: &Path,
    options: CompileOptions,
) -> Result<CompileOutput, CompileError> {
    let mut diags = CompilerDiagnostics::new();
    let graph = ModuleResolver::resolve_file(entry_path, &mut diags).map_err(|msg| {
        diags.error(
            entry_path.to_string_lossy(),
            b"",
            "E2000",
            msg,
            lunaria_syntax::Span::new(0, 0),
        );
        CompileError {
            diagnostics: diags.clone(),
        }
    })?;
    compile_graph(graph, diags, options)
}

fn compile_graph(
    graph: ModuleGraph,
    mut diags: CompilerDiagnostics,
    options: CompileOptions,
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

    let module = ir::module::generate_module_with_flags(
        &graph,
        &checked,
        options.strip_debug,
        options.optimize,
    )
    .map_err(|err| {
        let m = graph.get(err.module.unwrap_or(graph.entry));
        let span = err.span.unwrap_or_else(|| lunaria_syntax::Span::new(0, 0));
        diags.error(&m.path, m.source.as_bytes(), "E4001", err.message, span);
        CompileError {
            diagnostics: diags.clone(),
        }
    })?;

    let bytecode = module.encode();
    Ok(CompileOutput {
        graph,
        checked,
        module,
        bytecode,
        diagnostics: diags,
    })
}
