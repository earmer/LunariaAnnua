//! Module-level driver compiling a checked multi-file program through the unified SSA IR pipeline.

use std::collections::HashMap;
use std::path::Path;

use lunaria_vm::{DebugInfo, FunctionMeta, Instruction, Module, Opcode};

use crate::checker::{CheckedProgram, FnId};
use crate::ir::{LowerError, emit, lower, opt, regalloc};
use crate::resolver::ModuleGraph;
use crate::types::ModuleId;

/// Normalizes a module path for `.lbc` debug info (relative to `entry_dir`, forward slashes,
/// never exposing absolute local machine paths).
fn normalize_debug_path(path: &str, entry_dir: Option<&Path>) -> String {
    if path.starts_with('<') {
        return path.to_owned();
    }
    let p = Path::new(path);
    let rel = if let Some(dir) = entry_dir {
        p.strip_prefix(dir).ok().or_else(|| {
            let cp = p.canonicalize().ok()?;
            let cd = dir.canonicalize().ok()?;
            cp.strip_prefix(&cd).ok().map(Path::to_path_buf).map(|_| p)
        })
    } else {
        None
    };
    let chosen = if let Some(r) = rel {
        r.to_path_buf()
    } else if let (Some(dir), Ok(cp), Ok(cd)) = (
        entry_dir,
        p.canonicalize(),
        entry_dir.map_or(Err(std::io::Error::other("")), Path::canonicalize),
    ) {
        let _ = dir;
        cp.strip_prefix(&cd)
            .map(Path::to_path_buf)
            .unwrap_or_else(|_| p.file_name().map(Path::new).unwrap_or(p).to_path_buf())
    } else if p.is_absolute() {
        p.file_name().map(Path::new).unwrap_or(p).to_path_buf()
    } else {
        p.to_path_buf()
    };
    chosen.to_string_lossy().replace('\\', "/")
}

/// Compiles a checked multi-file program into a `lunaria_vm::Module` ready for execution or `.lbc` encoding.
pub fn generate_module(graph: &ModuleGraph, checked: &CheckedProgram) -> Result<Module, String> {
    generate_module_spanned(graph, checked).map_err(|e| e.message)
}

/// Compiles a checked multi-file program into a `lunaria_vm::Module`, preserving
/// the offending module and source span on lowering/codegen errors.
pub fn generate_module_spanned(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
) -> Result<Module, LowerError> {
    generate_module_spanned_with_options(graph, checked, false)
}

/// Compiles a checked multi-file program into a `lunaria_vm::Module`, optionally stripping
/// `.lbc` debug metadata (`files`, `func_names`, `line_table`).
pub fn generate_module_spanned_with_options(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
    strip_debug: bool,
) -> Result<Module, LowerError> {
    generate_module_with_flags(graph, checked, strip_debug, true)
}

/// Compiles a checked multi-file program with explicit debug and optimization flags.
///
/// `optimize == false` disables leaf-call inlining, SROA, LICM, BCE and BranchCmp
/// fusion. Predecessor recomputation, ARC elision, register allocation and
/// emission are mandatory and always run.
pub fn generate_module_with_flags(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
    strip_debug: bool,
    optimize: bool,
) -> Result<Module, LowerError> {
    let mut code = Vec::new();
    let mut constants = Vec::new();
    let mut const_map = HashMap::new();
    let mut fn_vm_index = HashMap::new();
    let mut host_imports = Vec::new();
    let mut host_import_map = HashMap::new();

    // Reserve VM function indices for all user/builtin functions.
    // Index 0 is reserved for the entry thunk if `main` exists.
    let entry_main = checked.find_entry_main(graph.entry);
    let base_idx = usize::from(entry_main.is_some());
    for (i, f) in checked.functions.iter().enumerate() {
        fn_vm_index.insert(f.id, base_idx + i);
    }

    // Reserve function metadata slots.
    let total_fns = base_idx + checked.functions.len();
    if total_fns > 256 {
        return Err("module exceeds the 256 bytecode function limit".into());
    }
    let mut functions = vec![
        FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 1,
        };
        total_fns
    ];

    let mut file_ids: HashMap<ModuleId, u32> = HashMap::new();
    let mut debug = if strip_debug {
        None
    } else {
        let entry_path = &graph.get(graph.entry).path;
        let entry_dir = if entry_path.starts_with('<') {
            None
        } else {
            Path::new(entry_path).parent().filter(|p| !p.as_os_str().is_empty())
        };
        let mut files = Vec::new();
        for m in &graph.modules {
            if !m.is_builtin {
                let fid = files.len() as u32;
                files.push(normalize_debug_path(&m.path, entry_dir));
                file_ids.insert(m.id, fid);
            }
        }
        let mut func_names = vec![String::new(); total_fns];
        if entry_main.is_some() {
            func_names[0] = "main".to_owned();
        }
        for f in &checked.functions {
            let vm_idx = fn_vm_index[&f.id];
            let m = graph.get(f.module);
            func_names[vm_idx] = if f.module == graph.entry {
                f.name.clone()
            } else {
                format!("{}.{}", m.name, f.name)
            };
        }
        Some(DebugInfo {
            files,
            func_names,
            line_table: Vec::new(),
        })
    };

    // Emit entry thunk at PC 0 if `main` exists:
    //   CALL arg_base=1, func_id=main_idx, ret_reg=0
    //   HALT
    if let Some(main_id) = entry_main {
        let main_vm_idx = fn_vm_index[&main_id] as u8;
        functions[0] = FunctionMeta {
            entry_pc: 0,
            num_params: 0,
            max_stack_size: 4,
        };
        code.push(Instruction::abc(Opcode::Call, 1, main_vm_idx, 0));
        code.push(Instruction::abc(Opcode::Halt, 0, 0, 0));
    }

    // Compile each function body through the unified SSA IR pipeline.
    let structs = lower::build_struct_table(checked);
    for i in 0..checked.functions.len() {
        let fn_id = FnId(i);
        let finfo = &checked.functions[i];
        let entry_pc = code.len() as u32;
        let file_id = file_ids.get(&finfo.module).copied();
        let Some(mut sem_func) =
            lower::lower_function_with_optimize(graph, checked, fn_id, file_id, optimize)?
        else {
            return Err(LowerError::at(
                finfo.module,
                finfo.span,
                format!("unsupported construct in `{}`", finfo.name),
            ));
        };
        #[cfg(any(debug_assertions, test))]
        crate::ir::verify::verify_ir(&sem_func, &structs).map_err(|msg| {
            LowerError::at(
                finfo.module,
                finfo.span,
                format!("verify_ir after lowering `{}`: {msg}", finfo.name),
            )
        })?;
        sem_func.recompute_preds();
        if optimize {
            opt::pass_sem_sroa(&mut sem_func);
            #[cfg(any(debug_assertions, test))]
            crate::ir::verify::verify_ir(&sem_func, &structs).map_err(|msg| {
                LowerError::at(
                    finfo.module,
                    finfo.span,
                    format!("verify_ir after opt `{}`: {msg}", finfo.name),
                )
            })?;
        }
        opt::pass_sem_arc(&mut sem_func, &structs);
        #[cfg(any(debug_assertions, test))]
        crate::ir::verify::verify_ir(&sem_func, &structs).map_err(|msg| {
            LowerError::at(
                finfo.module,
                finfo.span,
                format!("verify_ir after ARC `{}`: {msg}", finfo.name),
            )
        })?;
        let mut ir_func = crate::ir::expand::expand_slots(&sem_func, &structs)
            .map_err(|msg| LowerError::at(finfo.module, finfo.span, msg))?;
        opt::optimize_flat_with_flags(&mut ir_func, optimize);
        let ra = regalloc::allocate_regs(&ir_func)
            .map_err(|msg| LowerError::at(finfo.module, finfo.span, msg))?;
        let num_params: u8 = ir_func.params.iter().map(|(_, ty, _)| ty.slots().max(1)).sum();
        let mut emit_ctx = emit::EmitContext {
            code: &mut code,
            constants: &mut constants,
            const_map: &mut const_map,
            fn_vm_index: &fn_vm_index,
            host_imports: &mut host_imports,
            host_import_map: &mut host_import_map,
            debug: debug.as_mut(),
        };
        let max_stack = emit::emit_function(&mut emit_ctx, &ir_func, &ra)
            .map_err(|msg| LowerError::at(finfo.module, finfo.span, msg))?;
        let vm_idx = fn_vm_index[&fn_id];
        functions[vm_idx] = FunctionMeta {
            entry_pc,
            num_params,
            max_stack_size: max_stack,
        };
    }

    let mut module = Module::new(functions, constants, code);
    module.host_imports = host_imports;
    module.debug = debug;
    Ok(module)
}
