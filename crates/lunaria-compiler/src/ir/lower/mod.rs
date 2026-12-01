//! AST -> flat SSA IR lowering (`lower_function`).
//!
//! Lowers scalar, aggregate, control-flow (`if`, `while`, `for`, `match`, `break`,
//! `continue`), collection (`ArrGet1`/`ArrSet1`, slices, maps, strings), and call
//! constructs into flat SSA IR with explicit loop preheaders so `pass_array_licm`
//! and `pass_bce` can hoist `ArrHdr` and bounds checks out of hot loops.
//!
//! Returns `Ok(None)` for functions containing constructs not yet represented
//! in the flat SSA IR, allowing callers to handle fallback or diagnostics cleanly.

mod aggregate;
mod assign;
mod calls;
mod collections;
mod expr;
mod helpers;
mod inline;
mod loops;
mod maps;
mod opt_val;
mod stmt;
mod types;

use std::collections::HashMap;

use lunaria_syntax::{AstNode, Span};

use self::helpers::bind_param;
use self::types::{lower_type, slots_of};
use super::{BlockId, IrFunc, LowerError, Terminator, ValId};
use crate::checker::{CheckedProgram, FnId};
use crate::resolver::{LoadedModule, ModuleGraph};
use crate::types::{ModuleId, Type};

/// Unified lowered SSA value for both 1-slot scalars and multi-slot aggregates
/// (`str`, slices, value structs, optionals).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LoweredVal {
    pub(super) slots: Vec<ValId>,
    pub(super) ty: Type,
}

impl LoweredVal {
    pub(super) fn scalar(val: ValId, ty: Type) -> Self {
        Self {
            slots: vec![val],
            ty,
        }
    }

    pub(super) fn multi(slots: Vec<ValId>, ty: Type) -> Self {
        Self {
            slots,
            ty,
        }
    }

    pub(super) fn single(&self) -> Option<ValId> {
        (self.slots.len() == 1).then(|| self.slots[0])
    }
}

pub(super) struct LoopInfo {
    pub(super) header_bb: BlockId,
    pub(super) exit_bb: BlockId,
    pub(super) loop_vars: Vec<String>,
}

pub(super) struct Lowerer<'a> {
    pub(super) graph: &'a ModuleGraph,
    pub(super) checked: &'a CheckedProgram,
    pub(super) module: &'a LoadedModule,
    pub(super) mod_id: ModuleId,
    pub(super) file_id: Option<u32>,
    pub(super) current_span: Span,
    pub(super) fn_ret_ty: Type,
    pub(super) func: IrFunc,
    pub(super) cur_bb: BlockId,
    pub(super) env: HashMap<String, LoweredVal>,
    pub(super) terminated: bool,
    pub(super) loops: Vec<LoopInfo>,
    pub(super) optimize: bool,
}

/// Lowers `fn_id` to `IrFunc`, or returns `Ok(None)` if it uses a construct
/// not supported by the SSA IR lowerer.
pub fn lower_function(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
    fn_id: FnId,
    file_id: Option<u32>,
) -> Result<Option<IrFunc>, LowerError> {
    lower_function_with_optimize(graph, checked, fn_id, file_id, true)
}

/// Lowers `fn_id` with explicit control over AST-level optimizations.
///
/// When `optimize == false`, leaf-call inlining is skipped; the resulting IR
/// still goes through the mandatory ARC/regalloc/emit pipeline.
pub fn lower_function_with_optimize(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
    fn_id: FnId,
    file_id: Option<u32>,
    optimize: bool,
) -> Result<Option<IrFunc>, LowerError> {
    for s in &checked.structs {
        let total = slots_of(checked, &Type::Struct(s.id)).unwrap_or(usize::MAX);
        if total > 255 {
            return Err(LowerError::at(
                s.id.module,
                s.span,
                format!("struct `{}` exceeds the 255-slot limit ({total} slots)", s.name),
            ));
        }
    }
    let f = &checked.functions[fn_id.0];
    let module = graph.get(f.module);
    let AstNode::FnDecl {
        receiver,
        body,
        ..
    } = *module.arena.get(f.ast_id)
    else {
        return Ok(None);
    };

    let Some(ret_ty) = lower_type(checked, &f.ret) else {
        return Ok(None);
    };

    let mut func = IrFunc::new(fn_id, f.name.clone(), ret_ty);
    let entry = func.new_block();

    let mut env: HashMap<String, LoweredVal> = HashMap::new();
    if let Some(rid) = receiver
        && let AstNode::Param {
            name,
            ..
        } = *module.arena.get(rid)
        && let Some(rty) = &f.receiver_type
    {
        let Some(ev) = bind_param(&mut func, checked, rty) else {
            return Ok(None);
        };
        env.insert(module.interner.resolve(name).to_string(), ev);
    }
    for p in &f.params {
        let Some(ev) = bind_param(&mut func, checked, &p.ty) else {
            return Ok(None);
        };
        env.insert(p.name.clone(), ev);
    }

    let mut lowerer = Lowerer {
        graph,
        checked,
        module,
        mod_id: f.module,
        file_id,
        current_span: f.span,
        fn_ret_ty: f.ret.clone(),
        func,
        cur_bb: entry,
        env,
        terminated: false,
        loops: Vec::new(),
        optimize,
    };
    lowerer.set_span(f.span);

    let lowered = lowerer
        .lower_stmt(body)
        .map_err(|msg| LowerError::at(lowerer.mod_id, lowerer.current_span, msg))?;
    if !lowered {
        return Err(LowerError::at(
            lowerer.mod_id,
            lowerer.current_span,
            format!("unsupported construct in `{}`", f.name),
        ));
    }

    if !lowerer.terminated {
        let ret_ty = lowerer.fn_ret_ty.clone();
        let vals = if ret_ty == Type::Unit {
            vec![lowerer.emit_const_i64(0)]
        } else {
            lowerer
                .emit_default_vals(&ret_ty)
                .map_err(|msg| LowerError::at(lowerer.mod_id, lowerer.current_span, msg))?
        };
        lowerer.func.set_term(
            lowerer.cur_bb,
            Terminator::Return {
                vals,
            },
        );
    }

    Ok(Some(lowerer.func))
}
