//! `lunaria-cli` — library and `lunac` binary for compiling (`.luna` -> `.lbc`)
//! and executing Lunaria Annua programs on `lunaria-vm`.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use lunaria_compiler::{
    CompileError, CompileOptions, CompileOutput, Severity, compile_file, compile_file_with_options,
    compile_source,
};
use lunaria_stdlib::runtime::{
    Capabilities, CompileDiagnostic as StdCompileDiagnostic, CompileError as StdCompileError,
    HotReloadRuntime, ModuleCompiler,
};
use lunaria_vm::{Module, Vm, VmConfig, VmStatus};
use serde::{Deserialize, Serialize};

/// Real [`ModuleCompiler`] implementation backed by `lunaria-compiler`,
/// enabling [`HotReloadRuntime`] to compile `.luna` modules into `.lbc`.
#[derive(Clone, Copy, Debug, Default)]
pub struct LunariaCompiler;

impl ModuleCompiler for LunariaCompiler {
    fn compile(&self, source: &str, _caps: &Capabilities) -> Result<Vec<u8>, StdCompileError> {
        compile_source("<hot-reload>", source).map(|o| o.bytecode).map_err(|err| StdCompileError {
            diagnostics: err
                .diagnostics
                .items
                .into_iter()
                .map(|d| StdCompileDiagnostic {
                    line: d.line,
                    column: d.column,
                    code: d.code,
                    message: d.message,
                })
                .collect(),
        })
    }
}

/// Creates a [`HotReloadRuntime`] pre-wired with [`LunariaCompiler`] and standard library host functions.
pub fn new_hot_reload_runtime() -> HotReloadRuntime<LunariaCompiler> {
    HotReloadRuntime::with_stdlib(LunariaCompiler)
}

/// Options for `lunac build`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildOptions {
    pub input: PathBuf,
    pub output: Option<PathBuf>,
    pub strip: bool,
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

/// Structured report for a successful `lunac run`.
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
        trace: lunaria_vm::StackTrace,
    },
}

fn err_json(kind: &str, message: &str) -> String {
    serde_json::json!({ "status": "error", "kind": kind, "message": message }).to_string()
}

impl CliError {
    /// Formats the error as compact JSON suitable for `--json` or agent retry loops.
    pub fn to_json(&self) -> String {
        match self {
            Self::Compile(e) => e.to_json().unwrap_or_else(|_| "[]".to_owned()),
            Self::Io(m) => err_json("io", m),
            Self::Decode(m) => err_json("decode", m),
            Self::EntryNotFound(n) => {
                err_json("entry_not_found", &format!("entry function `{n}` not found"))
            }
            Self::RuntimeTrap {
                status,
                fuel_remaining,
                trace,
            } => {
                let frames: Vec<_> = trace
                    .frames
                    .iter()
                    .map(|fr| {
                        serde_json::json!({
                            "fn_id": fr.fn_id,
                            "pc": fr.pc,
                            "pc_offset_in_fn": fr.pc_offset_in_fn,
                            "func_name": fr.func_name,
                            "file": fr.file,
                            "line": fr.line,
                        })
                    })
                    .collect();
                serde_json::json!({
                    "status": status_label(*status),
                    "kind": "trap",
                    "fuel_remaining": fuel_remaining,
                    "frames": frames,
                })
                .to_string()
            }
        }
    }
}

/// Formats compiler diagnostics in human-readable form with source snippets and carets.
pub fn format_compile_error(err: &CompileError) -> String {
    let mut source_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut out = Vec::with_capacity(err.diagnostics.items.len());
    for d in &err.diagnostics.items {
        let sev = match d.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let src_opt = source_cache.entry(d.file.clone()).or_insert_with(|| {
            if d.file.starts_with('<') {
                None
            } else {
                fs::read_to_string(&d.file).ok()
            }
        });
        let source_line = src_opt.as_deref().and_then(|src| {
            (d.line >= 1).then(|| src.lines().nth((d.line - 1) as usize)).flatten()
        });
        if let Some(line_text) = source_line {
            let line_num = d.line.to_string();
            let pad = " ".repeat(line_num.len());
            let line_chars = line_text.chars().count();
            let col_0 = (d.column.saturating_sub(1) as usize).min(line_chars);
            let span_bytes = d.span.end.saturating_sub(d.span.start) as usize;
            let max_width = line_chars.saturating_sub(col_0).max(1);
            let width = span_bytes.clamp(1, max_width);
            let caret_pad = " ".repeat(col_0);
            let mut underline = String::with_capacity(width);
            underline.push('^');
            for _ in 1..width {
                underline.push('~');
            }
            out.push(format!(
                "{sev}[{}]: {}\n{pad}--> {}:{}:{}\n{pad} |\n{line_num} | {line_text}\n{pad} | {caret_pad}{underline}",
                d.code, d.message, d.file, d.line, d.column
            ));
        } else {
            out.push(format!(
                "{sev}[{}]: {}\n --> {}:{}:{}",
                d.code, d.message, d.file, d.line, d.column
            ));
        }
    }
    out.join("\n")
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compile(e) => write!(f, "{}", format_compile_error(e)),
            Self::Io(m) => write!(f, "I/O error: {m}"),
            Self::Decode(m) => write!(f, "bytecode decode error: {m}"),
            Self::EntryNotFound(n) => write!(f, "entry function `{n}` not found"),
            Self::RuntimeTrap {
                trace,
                ..
            } => write!(f, "{trace}"),
        }
    }
}

impl std::error::Error for CliError {}

/// Usage string for `lunac`.
pub const USAGE: &str = "\
Usage:
  lunac build <input.luna> [-o <output.lbc>] [--strip] [--json]
  lunac run <input.luna | input.lbc> [--entry <fn_name>] [--fuel <n>] [--json]
  lunac --help";

/// Parses CLI arguments (excluding `argv[0]`).
pub fn parse_args<I, S>(args: I) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut it = args.into_iter().map(|s| s.as_ref().to_owned());
    match it.next().as_deref() {
        None | Some("-h" | "--help" | "help") => Ok(CliCommand::Help),
        Some("build") => parse_subcommand("build", "<input.luna>", &mut it),
        Some("run") => parse_subcommand("run", "<input.luna | input.lbc>", &mut it),
        Some(other) => Err(format!("unknown subcommand `{other}`\n{USAGE}")),
    }
}

fn parse_subcommand(
    sub: &str,
    placeholder: &str,
    it: &mut impl Iterator<Item = String>,
) -> Result<CliCommand, String> {
    let (mut input, mut output, mut entry, mut fuel, mut strip, mut json) =
        (None, None, None, None, false, false);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "--json" => json = true,
            "--strip" if sub == "build" => strip = true,
            "-o" | "--output" if sub == "build" => {
                output =
                    Some(PathBuf::from(it.next().ok_or("missing path after `-o` / `--output`")?));
            }
            "--entry" if sub == "run" => {
                entry = Some(it.next().ok_or("missing function name after `--entry`")?);
            }
            "--fuel" if sub == "run" => {
                let raw = it.next().ok_or("missing integer after `--fuel`")?;
                let n = raw
                    .parse::<i32>()
                    .map_err(|_| format!("invalid `--fuel` value `{raw}` (expected i32)"))?;
                if n < 0 {
                    return Err(format!("`--fuel` must be non-negative, got {n}"));
                }
                fuel = Some(n);
            }
            f if f.starts_with('-') => return Err(format!("unknown flag `{f}` for `lunac {sub}`")),
            p if input.is_some() => return Err(format!("unexpected extra argument `{p}`")),
            p => input = Some(PathBuf::from(p)),
        }
    }
    let input =
        input.ok_or_else(|| format!("missing `{placeholder}` for `lunac {sub}`\n{USAGE}"))?;
    Ok(if sub == "build" {
        CliCommand::Build(BuildOptions {
            input,
            output,
            strip,
            json,
        })
    } else {
        CliCommand::Run(RunOptions {
            input,
            entry,
            fuel,
            json,
        })
    })
}

fn io_err(action: &str, path: &Path, e: std::io::Error) -> CliError {
    CliError::Io(format!("failed to {action} `{}`: {e}", path.display()))
}

/// Compiles a `.luna` file (with all transitive `import`s) and writes `.lbc` bytecode to disk.
pub fn build_file(opts: &BuildOptions) -> Result<BuildReport, CliError> {
    let out = compile_file_with_options(
        &opts.input,
        CompileOptions {
            strip_debug: opts.strip,
        },
    )
    .map_err(CliError::Compile)?;
    let output_path = opts.output.clone().unwrap_or_else(|| opts.input.with_extension("lbc"));
    if let Some(p) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(p).map_err(|e| io_err("create directory", p, e))?;
    }
    fs::write(&output_path, &out.bytecode).map_err(|e| io_err("write", &output_path, e))?;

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
    let is_lbc = opts.input.extension().is_some_and(|e| e.eq_ignore_ascii_case("lbc"));
    let (module, entry_pc) = if is_lbc {
        let bytes = fs::read(&opts.input).map_err(|e| io_err("read", &opts.input, e))?;
        let module = Module::decode(&bytes).map_err(|e| CliError::Decode(format!("{e:?}")))?;
        let pc = match opts.entry.as_deref() {
            None | Some("main") => 0,
            Some(s) => s
                .parse::<usize>()
                .ok()
                .and_then(|i| module.functions.get(i))
                .map(|f| f.entry_pc)
                .ok_or_else(|| {
                    CliError::EntryNotFound(format!("{s} (for .lbc, use numeric function index)"))
                })?,
        };
        (module, pc)
    } else {
        let out = compile_file(&opts.input).map_err(CliError::Compile)?;
        let pc = resolve_entry_pc(&out, opts.entry.as_deref())?;
        (out.module, pc)
    };

    let mut config = VmConfig::default();
    if let Some(fuel) = opts.fuel {
        config.initial_fuel = fuel;
    }
    let mut vm = Vm::with_config(&module, config);
    if !module.host_imports.is_empty() {
        let mut hosts = lunaria_vm::HostRegistry::new();
        lunaria_stdlib::register_stdlib(&mut hosts);
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        lunaria_stdlib::register_fs(
            &mut hosts,
            std::sync::Arc::new(lunaria_stdlib::LocalFsVfs::new(cwd)),
        );
        vm.bind_hosts(&hosts).map_err(CliError::Io)?;
    }
    let status = vm.run(entry_pc);
    if status != VmStatus::Ok {
        return Err(CliError::RuntimeTrap {
            status,
            fuel_remaining: vm.fuel(),
            trace: vm.stack_trace(),
        });
    }
    let raw_result = vm.reg(0).unwrap_or(0);
    Ok(RunReport {
        status: "OK".to_owned(),
        result: raw_result as i64,
        raw_result,
        fuel_remaining: vm.fuel(),
    })
}

fn resolve_entry_pc(out: &CompileOutput, entry: Option<&str>) -> Result<u32, CliError> {
    let main_fn = out.checked.find_entry_main(out.graph.entry);
    match entry {
        None | Some("main") => {
            main_fn.map(|_| 0).ok_or_else(|| CliError::EntryNotFound("main".to_owned()))
        }
        Some(name) => out
            .checked
            .functions
            .iter()
            .enumerate()
            .find(|(_, f)| {
                f.module == out.graph.entry && f.receiver_type.is_none() && f.name == name
            })
            .and_then(|(i, _)| out.module.functions.get(usize::from(main_fn.is_some()) + i))
            .map(|m| m.entry_pc)
            .ok_or_else(|| CliError::EntryNotFound(name.to_owned())),
    }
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

fn finish<T: Serialize>(
    res: Result<T, CliError>,
    json: bool,
    human: impl FnOnce(&T) -> String,
) -> (i32, String, String) {
    match res {
        Ok(r) => {
            let s = if json {
                serde_json::to_string(&r).unwrap_or_default()
            } else {
                human(&r)
            };
            (0, format!("{s}\n"), String::new())
        }
        Err(e) => {
            let s = if json {
                e.to_json()
            } else {
                e.to_string()
            };
            (1, String::new(), format!("{s}\n"))
        }
    }
}

/// Executes a parsed [`CliCommand`], returning `(exit_code, stdout, stderr)`.
pub fn execute(cmd: CliCommand) -> (i32, String, String) {
    match cmd {
        CliCommand::Help => (0, format!("{USAGE}\n"), String::new()),
        CliCommand::Build(opts) => finish(build_file(&opts), opts.json, |r| {
            format!(
                "built {} -> {} ({} bytes, {} functions, {} instructions)",
                r.input, r.output, r.bytecode_bytes, r.functions, r.instructions
            )
        }),
        CliCommand::Run(opts) => {
            finish(run_file(&opts), opts.json, |r| format!("{} {}", r.status, r.result))
        }
    }
}
