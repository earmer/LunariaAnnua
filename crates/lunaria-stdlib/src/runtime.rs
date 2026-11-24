//! `std.runtime` — `ModuleCompiler` trait, `HotReloadRuntime` (`compile_module` loop
//! loading `.lbc` into `lunaria-vm::Vm`), and a pluggable `MockModuleCompiler`.

use lunaria_vm::{DecodeError, Instruction, Module, Opcode, Vm, VmStatus};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// Static lifecycle capability guards (`SPECIFICATION.md` §7.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Capability {
    NoAlloc,
    ReadonlyAppend,
    Transactional,
    Sandbox,
}

/// Capability and fuel budget supplied to [`HotReloadRuntime::compile_module`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub max_fuel: i32,
    pub guards: Vec<Capability>,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            max_fuel: lunaria_vm::DEFAULT_FUEL,
            guards: vec![Capability::Sandbox],
        }
    }
}

/// Compact diagnostic emitted when dynamic compilation fails (for AI Agent self-healing).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompileDiagnostic {
    pub line: u32,
    pub column: u32,
    pub code: String,
    pub message: String,
}

/// Compilation failure carrying structured diagnostics.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompileError {
    pub diagnostics: Vec<CompileDiagnostic>,
}

impl CompileError {
    pub fn single(
        line: u32,
        column: u32,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            diagnostics: vec![CompileDiagnostic {
                line,
                column,
                code: code.into(),
                message: message.into(),
            }],
        }
    }

    /// Serializes diagnostics to compact JSON for agent self-healing retry loops.
    pub fn to_compact_json(&self) -> String {
        serde_json::to_string(&self.diagnostics).unwrap_or_else(|_| "[]".to_owned())
    }
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "compile failed with {} diagnostic(s)", self.diagnostics.len())
    }
}

impl std::error::Error for CompileError {}

/// Pluggable compiler backend that compiles Lunaria source into `.lbc` bytecode bytes.
pub trait ModuleCompiler {
    fn compile(&self, source: &str, caps: &Capabilities) -> Result<Vec<u8>, CompileError>;
}

/// Lightweight mock compiler for tests and standalone stdlib usage.
///
/// Recognizes `return <i16>` lines and emits a valid `.lbc` module (`LoadImm r0, <val>; Halt`).
/// Empty sources or lines containing `ERROR` produce structured [`CompileError`] diagnostics.
#[derive(Clone, Copy, Debug, Default)]
pub struct MockModuleCompiler;

impl ModuleCompiler for MockModuleCompiler {
    fn compile(&self, source: &str, _caps: &Capabilities) -> Result<Vec<u8>, CompileError> {
        let trimmed = source.trim();
        if trimmed.is_empty() {
            return Err(CompileError::single(1, 1, "E0001", "empty module source"));
        }
        for (idx, line) in trimmed.lines().enumerate() {
            if line.contains("ERROR") {
                return Err(CompileError::single(
                    (idx + 1) as u32,
                    1,
                    "E0002",
                    "syntax error marker encountered",
                ));
            }
        }
        let return_val = trimmed
            .lines()
            .find_map(|line| line.trim().strip_prefix("return "))
            .and_then(|rest| rest.trim().parse::<i16>().ok())
            .unwrap_or(0);

        let module = Module::new(
            vec![],
            vec![],
            vec![
                Instruction::ad_signed(Opcode::LoadImm, 0, return_val),
                Instruction::abc(Opcode::Halt, 0, 0, 0),
            ],
        );
        Ok(module.encode())
    }
}

/// Errors returned by [`HotReloadRuntime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeError {
    Compile(CompileError),
    Decode(DecodeError),
    ModuleNotFound(String),
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compile(err) => write!(f, "{err}"),
            Self::Decode(err) => write!(f, "bytecode decode error: {err:?}"),
            Self::ModuleNotFound(name) => write!(f, "module not loaded: {name}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

/// Metadata returned when a module is compiled and loaded into [`HotReloadRuntime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedModuleInfo {
    pub name: String,
    pub generation: u64,
    pub bytecode_len: usize,
}

/// Result of executing a loaded module in `lunaria-vm::Vm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionResult {
    pub status: VmStatus,
    pub r0: Option<u64>,
    pub fuel_remaining: i32,
}

struct LoadedModule {
    generation: u64,
    module: Module,
    caps: Capabilities,
}

/// Hot-compilation runtime managing live `.lbc` modules and executing them on `lunaria-vm::Vm`.
pub struct HotReloadRuntime<C: ModuleCompiler> {
    compiler: C,
    modules: HashMap<String, LoadedModule>,
}

impl<C: ModuleCompiler> HotReloadRuntime<C> {
    pub fn new(compiler: C) -> Self {
        Self {
            compiler,
            modules: HashMap::new(),
        }
    }

    pub fn compiler(&self) -> &C {
        &self.compiler
    }

    /// Compiles `source` via the pluggable [`ModuleCompiler`], decodes the `.lbc` bytecode,
    /// and hot-swaps the loaded module under `name` (incrementing its generation counter).
    pub fn compile_module(
        &mut self,
        name: impl Into<String>,
        source: &str,
        caps: Capabilities,
    ) -> Result<LoadedModuleInfo, RuntimeError> {
        let name = name.into();
        let lbc = self.compiler.compile(source, &caps).map_err(RuntimeError::Compile)?;
        let bytecode_len = lbc.len();
        let module = Module::decode(&lbc).map_err(RuntimeError::Decode)?;
        let generation = self.modules.get(&name).map_or(1, |m| m.generation + 1);
        self.modules.insert(
            name.clone(),
            LoadedModule {
                generation,
                module,
                caps,
            },
        );
        Ok(LoadedModuleInfo {
            name,
            generation,
            bytecode_len,
        })
    }

    /// Executes a loaded module from `entry_pc` on a fresh `lunaria-vm::Vm` using its fuel budget.
    pub fn execute(&self, name: &str, entry_pc: u32) -> Result<ExecutionResult, RuntimeError> {
        let loaded =
            self.modules.get(name).ok_or_else(|| RuntimeError::ModuleNotFound(name.to_owned()))?;
        let mut vm = Vm::new(&loaded.module);
        vm.set_fuel(loaded.caps.max_fuel);
        let status = vm.run(entry_pc);
        Ok(ExecutionResult {
            status,
            r0: vm.reg(0),
            fuel_remaining: vm.fuel(),
        })
    }

    pub fn generation(&self, name: &str) -> Option<u64> {
        self.modules.get(name).map(|m| m.generation)
    }

    pub fn unload(&mut self, name: &str) -> bool {
        self.modules.remove(name).is_some()
    }
}
