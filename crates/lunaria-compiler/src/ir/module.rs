//! Module-level driver compiling a checked multi-file program through the unified SSA IR pipeline.

use std::collections::HashMap;

use lunaria_vm::{FunctionMeta, Instruction, Module, Opcode};

use crate::checker::{CheckedProgram, FnId};
use crate::ir::{LowerError, emit, lower, opt, regalloc};
use crate::resolver::ModuleGraph;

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
    for i in 0..checked.functions.len() {
        let fn_id = FnId(i);
        let finfo = &checked.functions[i];
        let entry_pc = code.len() as u32;
        let Some(mut ir_func) = lower::lower_function(graph, checked, fn_id)? else {
            return Err(LowerError::at(
                finfo.module,
                finfo.span,
                format!("unsupported construct in `{}`", finfo.name),
            ));
        };
        opt::optimize(&mut ir_func);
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
    Ok(module)
}
