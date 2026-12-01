//! `std.runtime` — `ModuleCompiler` trait and `HotReloadRuntime` (`compile_module` loop
//! loading `.lbc` into `lunaria-vm::Vm`).

use lunaria_vm::{DecodeError, HostCall, HostRegistry, Module, StackTrace, Vm, VmConfig, VmStatus};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Static lifecycle capability guards (`SPECIFICATION.md` §7.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Capability {
    NoAlloc,
    ReadonlyAppend,
    Transactional,
}

/// Resource limits and static guards supplied to [`HotReloadRuntime::compile_module`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub max_fuel: u64,
    pub max_heap_bytes: usize,
    pub guards: Vec<Capability>,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            max_fuel: lunaria_vm::DEFAULT_FUEL,
            max_heap_bytes: 64 * 1024 * 1024,
            guards: Vec::new(),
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

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "compile failed with {} diagnostic(s)", self.diagnostics.len())
    }
}

impl std::error::Error for CompileError {}

/// Pluggable compiler backend that compiles Lunaria source into `.lbc` bytecode bytes.
pub trait ModuleCompiler {
    fn compile(&self, source: &str, caps: &Capabilities) -> Result<Vec<u8>, CompileError>;
}

/// Errors returned by [`HotReloadRuntime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeError {
    Compile(CompileError),
    Decode(DecodeError),
    ModuleNotFound(String),
    UnresolvedHost(String),
}

impl_display_error!(RuntimeError, self =>
    Self::Compile(err) => |f: &mut std::fmt::Formatter<'_>| write!(f, "{err}"),
    Self::Decode(err) => |f: &mut std::fmt::Formatter<'_>| write!(f, "bytecode decode error: {err:?}"),
    Self::ModuleNotFound(name) => |f: &mut std::fmt::Formatter<'_>| write!(f, "module not loaded: {name}"),
    Self::UnresolvedHost(msg) => |f: &mut std::fmt::Formatter<'_>| write!(f, "{msg}"),
);

/// Metadata returned when a module is compiled and loaded into [`HotReloadRuntime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedModuleInfo {
    pub name: String,
    pub generation: u64,
    pub bytecode_len: usize,
}

/// Result of executing a loaded module in `lunaria-vm::Vm`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionResult {
    pub status: VmStatus,
    pub r0: Option<u64>,
    pub fuel_remaining: u64,
    pub stack_trace: Option<StackTrace>,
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
    hosts: HostRegistry,
}

impl<C: ModuleCompiler> HotReloadRuntime<C> {
    pub fn new(compiler: C) -> Self {
        Self {
            compiler,
            modules: HashMap::new(),
            hosts: HostRegistry::new(),
        }
    }

    /// Creates a runtime pre-populated with `std.math` and `std.io` host bindings.
    pub fn with_stdlib(compiler: C) -> Self {
        let mut rt = Self::new(compiler);
        crate::register_stdlib(&mut rt.hosts);
        rt
    }

    /// Registers a safe Rust host callback under `name`.
    pub fn register_host_fn<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(&mut HostCall<'_>) -> Result<(), u32> + Send + Sync + 'static,
    {
        self.hosts.register(name, f);
    }

    pub fn hosts_mut(&mut self) -> &mut HostRegistry {
        &mut self.hosts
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

    /// Executes a loaded module from `entry_pc` on a fresh `lunaria-vm::Vm` using its resource caps
    /// and registered host functions.
    pub fn execute(&self, name: &str, entry_pc: u32) -> Result<ExecutionResult, RuntimeError> {
        let loaded =
            self.modules.get(name).ok_or_else(|| RuntimeError::ModuleNotFound(name.to_owned()))?;
        let mut vm = Vm::with_config(
            &loaded.module,
            VmConfig {
                initial_fuel: loaded.caps.max_fuel,
                max_heap_bytes: loaded.caps.max_heap_bytes,
                ..VmConfig::default()
            },
        );
        vm.bind_hosts(&self.hosts).map_err(RuntimeError::UnresolvedHost)?;
        let status = vm.run(entry_pc);
        let stack_trace = (status != VmStatus::Ok).then(|| vm.stack_trace());
        Ok(ExecutionResult {
            status,
            r0: vm.reg(0),
            fuel_remaining: vm.fuel(),
            stack_trace,
        })
    }

    pub fn generation(&self, name: &str) -> Option<u64> {
        self.modules.get(name).map(|m| m.generation)
    }

    pub fn unload(&mut self, name: &str) -> bool {
        self.modules.remove(name).is_some()
    }
}
