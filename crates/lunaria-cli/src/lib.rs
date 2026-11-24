//! `lunaria-cli` — library and `lunac` binary for compiling (`.luna` -> `.lbc`)
//! and executing Lunaria Annua programs on `lunaria-vm`.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use lunaria_compiler::{CompileError, CompileOutput, compile_file, compile_source};
use lunaria_stdlib::runtime::{
    Capabilities, CompileDiagnostic as StdCompileDiagnostic, CompileError as StdCompileError,
    HotReloadRuntime, ModuleCompiler,
};
use lunaria_vm::{DEFAULT_FUEL, Module, Vm, VmConfig, VmStatus};
use serde::{Deserialize, Serialize};

/// Real [`ModuleCompiler`] implementation backed by `lunaria-compiler`,
/// enabling [`HotReloadRuntime`] to compile `.luna` modules into `.lbc`.
#[derive(Clone, Copy, Debug, Default)]
pub struct LunariaCompiler;

impl ModuleCompiler for LunariaCompiler {
    fn compile(&self, source: &str, _caps: &Capabilities) -> Result<Vec<u8>, StdCompileError> {
        compile_source("<hot-reload>", source).map(|out| out.bytecode).map_err(|err| {
            let diagnostics = err
                .diagnostics
                .items
                .iter()
                .map(|d| StdCompileDiagnostic {
                    line: d.line,
                    column: d.column,
                    code: d.code.clone(),
                    message: d.message.clone(),
                })
                .collect();
            StdCompileError {
                diagnostics,
            }
        })
    }
}

/// Creates a [`HotReloadRuntime`] pre-wired with [`LunariaCompiler`].
pub fn new_hot_reload_runtime() -> HotReloadRuntime<LunariaCompiler> {
    HotReloadRuntime::new(LunariaCompiler)
}

/// Options for `lunac build`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildOptions {
    pub input: PathBuf,
    pub output: Option<PathBuf>,
    pub json: bool,
}

/// Structured report for a successful `lunac build`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildReport {
    pub status: String,
    pub input: String,
    pub output: String,
    pub bytecode_bytes: usize,
    pub functions: usize,
    pub constants: usize,
    pub instructions: usize,
}

/// Options for `lunac run`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOptions {
    pub input: PathBuf,
    pub entry: Option<String>,
    pub fuel: Option<i32>,
    pub json: bool,
}

/// Structured report for `lunac run`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReport {
    pub status: String,
    pub result: i64,
    pub raw_result: u64,
    pub fuel_remaining: i32,
}

/// Parsed CLI command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCommand {
    Build(BuildOptions),
    Run(RunOptions),
    Help,
}

/// Errors produced by `lunac` operations.
#[derive(Debug)]
pub enum CliError {
    Compile(CompileError),
    Io(String),
    Decode(String),
    EntryNotFound(String),
    RuntimeTrap {
        status: VmStatus,
        fuel_remaining: i32,
    },
}

impl CliError {
    /// Formats the error as compact JSON suitable for `--json` or agent retry loops.
    pub fn to_json(&self) -> String {
        match self {
            CliError::Compile(err) => err.to_json().unwrap_or_else(|_| "[]".to_owned()),
            CliError::Io(msg) => serde_json::json!({
                "status": "error",
                "kind": "io",
                "message": msg,
            })
            .to_string(),
            CliError::Decode(msg) => serde_json::json!({
                "status": "error",
                "kind": "decode",
                "message": msg,
            })
            .to_string(),
            CliError::EntryNotFound(name) => serde_json::json!({
                "status": "error",
                "kind": "entry_not_found",
                "message": format!("entry function `{name}` not found"),
            })
            .to_string(),
            CliError::RuntimeTrap {
                status,
                fuel_remaining,
            } => serde_json::json!({
                "status": status_label(*status),
                "kind": "trap",
                "fuel_remaining": fuel_remaining,
            })
            .to_string(),
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::Compile(err) => {
                write!(f, "{}", err.to_json().unwrap_or_else(|_| "[]".to_owned()))
            }
            CliError::Io(msg) => write!(f, "I/O error: {msg}"),
            CliError::Decode(msg) => write!(f, "bytecode decode error: {msg}"),
            CliError::EntryNotFound(name) => write!(f, "entry function `{name}` not found"),
            CliError::RuntimeTrap {
                status,
                fuel_remaining,
            } => write!(f, "VM trap: {} (fuel_remaining={fuel_remaining})", status_label(*status)),
        }
    }
}

impl std::error::Error for CliError {}

/// Usage string for `lunac`.
pub const USAGE: &str = "\
Usage:
  lunac build <input.luna> [-o <output.lbc>] [--json]
  lunac run <input.luna | input.lbc> [--entry <fn_name>] [--fuel <n>] [--json]
  lunac --help";

/// Parses CLI arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
    if items.is_empty() {
        return Ok(CliCommand::Help);
    }

    match items[0].as_str() {
        "-h" | "--help" | "help" => Ok(CliCommand::Help),
        "build" => parse_build_args(&items[1..]),
        "run" => parse_run_args(&items[1..]),
        other => Err(format!("unknown subcommand `{other}`\n{USAGE}")),
    }
}

fn parse_build_args(args: &[String]) -> Result<CliCommand, String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut json = false;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "--json" => {
                json = true;
                i += 1;
            }
            "-o" | "--output" => {
                let Some(val) = args.get(i + 1) else {
                    return Err("missing path after `-o` / `--output`".to_owned());
                };
                output = Some(PathBuf::from(val));
                i += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `lunac build`"));
            }
            positional => {
                if input.is_some() {
                    return Err(format!("unexpected extra argument `{positional}`"));
                }
                input = Some(PathBuf::from(positional));
                i += 1;
            }
        }
    }

    let Some(input) = input else {
        return Err(format!("missing `<input.luna>` for `lunac build`\n{USAGE}"));
    };

    Ok(CliCommand::Build(BuildOptions {
        input,
        output,
        json,
    }))
}

fn parse_run_args(args: &[String]) -> Result<CliCommand, String> {
    let mut input: Option<PathBuf> = None;
    let mut entry: Option<String> = None;
    let mut fuel: Option<i32> = None;
    let mut json = false;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "--json" => {
                json = true;
                i += 1;
            }
            "--entry" => {
                let Some(val) = args.get(i + 1) else {
                    return Err("missing function name after `--entry`".to_owned());
                };
                entry = Some(val.clone());
                i += 2;
            }
            "--fuel" => {
                let Some(val) = args.get(i + 1) else {
                    return Err("missing integer after `--fuel`".to_owned());
                };
                let parsed = val
                    .parse::<i32>()
                    .map_err(|_| format!("invalid `--fuel` value `{val}` (expected i32)"))?;
                if parsed < 0 {
                    return Err(format!("`--fuel` must be non-negative, got {parsed}"));
                }
                fuel = Some(parsed);
                i += 2;
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag `{flag}` for `lunac run`"));
            }
            positional => {
                if input.is_some() {
                    return Err(format!("unexpected extra argument `{positional}`"));
                }
                input = Some(PathBuf::from(positional));
                i += 1;
            }
        }
    }

    let Some(input) = input else {
        return Err(format!("missing `<input.luna | input.lbc>` for `lunac run`\n{USAGE}"));
    };

    Ok(CliCommand::Run(RunOptions {
        input,
        entry,
        fuel,
        json,
    }))
}

/// Compiles a `.luna` file (with all transitive `import`s) and writes `.lbc` bytecode to disk.
pub fn build_file(opts: &BuildOptions) -> Result<BuildReport, CliError> {
    let out = compile_file(&opts.input).map_err(CliError::Compile)?;
    let output_path = opts.output.clone().unwrap_or_else(|| default_lbc_path(&opts.input));
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| {
            CliError::Io(format!("failed to create directory `{}`: {e}", parent.display()))
        })?;
    }
    fs::write(&output_path, &out.bytecode)
        .map_err(|e| CliError::Io(format!("failed to write `{}`: {e}", output_path.display())))?;

    Ok(BuildReport {
        status: "ok".to_owned(),
        input: opts.input.display().to_string(),
        output: output_path.display().to_string(),
        bytecode_bytes: out.bytecode.len(),
        functions: out.module.functions.len(),
        constants: out.module.constants.len(),
        instructions: out.module.code.len(),
    })
}

/// Compiles (if `.luna`) or decodes (if `.lbc`) and executes on `lunaria_vm::Vm`.
pub fn run_file(opts: &RunOptions) -> Result<RunReport, CliError> {
    let is_lbc = opts
        .input
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lbc"));

    let (module, entry_pc) = if is_lbc {
        let bytes = fs::read(&opts.input)
            .map_err(|e| CliError::Io(format!("failed to read `{}`: {e}", opts.input.display())))?;
        let module = Module::decode(&bytes).map_err(|e| CliError::Decode(format!("{e:?}")))?;
        let entry_pc = match opts.entry.as_deref() {
            None | Some("main") => 0u32,
            Some(other) => {
                let idx = other.parse::<usize>().map_err(|_| {
                    CliError::EntryNotFound(format!(
                        "{other} (named --entry requires .luna source; .lbc accepts numeric function index)"
                    ))
                })?;
                module
                    .functions
                    .get(idx)
                    .map(|f| f.entry_pc)
                    .ok_or_else(|| CliError::EntryNotFound(other.to_owned()))?
            }
        };
        (module, entry_pc)
    } else {
        let out = compile_file(&opts.input).map_err(CliError::Compile)?;
        let entry_pc = resolve_entry_pc(&out, opts.entry.as_deref())?;
        (out.module, entry_pc)
    };

    let config = VmConfig {
        initial_fuel: opts.fuel.unwrap_or(DEFAULT_FUEL),
        ..VmConfig::default()
    };
    let mut vm = Vm::with_config(&module, config);
    let status = vm.run(entry_pc);
    let fuel_remaining = vm.fuel();

    if status != VmStatus::Ok {
        return Err(CliError::RuntimeTrap {
            status,
            fuel_remaining,
        });
    }

    let raw_result = vm.reg(0).unwrap_or(0);
    Ok(RunReport {
        status: status_label(status).to_owned(),
        result: raw_result as i64,
        raw_result,
        fuel_remaining,
    })
}

fn resolve_entry_pc(out: &CompileOutput, entry: Option<&str>) -> Result<u32, CliError> {
    let entry_main = out.checked.find_entry_main(out.graph.entry);
    match entry {
        None | Some("main") => {
            if entry_main.is_some() {
                Ok(0)
            } else {
                Err(CliError::EntryNotFound("main".to_owned()))
            }
        }
        Some(name) => {
            let base_idx = usize::from(entry_main.is_some());
            for (i, f) in out.checked.functions.iter().enumerate() {
                if f.module == out.graph.entry && f.receiver_type.is_none() && f.name == name {
                    let vm_idx = base_idx + i;
                    if let Some(meta) = out.module.functions.get(vm_idx) {
                        return Ok(meta.entry_pc);
                    }
                }
            }
            Err(CliError::EntryNotFound(name.to_owned()))
        }
    }
}

fn default_lbc_path(input: &Path) -> PathBuf {
    input.with_extension("lbc")
}

fn status_label(status: VmStatus) -> &'static str {
    match status {
        VmStatus::Ok => "OK",
        VmStatus::Yielded => "YIELDED",
        VmStatus::TrapFuel => "TRAP_FUEL",
        VmStatus::TrapOob => "TRAP_OOB",
        VmStatus::TrapOom => "TRAP_OOM",
    }
}

/// Executes a parsed [`CliCommand`], returning `(exit_code, stdout, stderr)`.
pub fn execute(cmd: CliCommand) -> (i32, String, String) {
    match cmd {
        CliCommand::Help => (0, format!("{USAGE}\n"), String::new()),
        CliCommand::Build(opts) => match build_file(&opts) {
            Ok(report) => {
                if opts.json {
                    let json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_owned());
                    (0, format!("{json}\n"), String::new())
                } else {
                    (
                        0,
                        format!(
                            "built {} -> {} ({} bytes, {} functions, {} instructions)\n",
                            report.input,
                            report.output,
                            report.bytecode_bytes,
                            report.functions,
                            report.instructions
                        ),
                        String::new(),
                    )
                }
            }
            Err(err) => {
                let msg = if opts.json || matches!(err, CliError::Compile(_)) {
                    err.to_json()
                } else {
                    err.to_string()
                };
                (1, String::new(), format!("{msg}\n"))
            }
        },
        CliCommand::Run(opts) => match run_file(&opts) {
            Ok(report) => {
                if opts.json {
                    let json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_owned());
                    (0, format!("{json}\n"), String::new())
                } else {
                    (0, format!("{} {}\n", report.status, report.result), String::new())
                }
            }
            Err(err) => {
                let msg = if opts.json || matches!(err, CliError::Compile(_)) {
                    err.to_json()
                } else {
                    err.to_string()
                };
                (1, String::new(), format!("{msg}\n"))
            }
        },
    }
}
