//! AST -> Semantic SSA IR lowering (`lower_function`).
//!
//! Lowers scalar, aggregate, control-flow (`if`, `while`, `for`, `match`, `break`,
//! `continue`), collection, map, string, and call constructs into [`SemFunc`]
//! where every logical value is a single `ValId` with its exact [`SemType`].

mod aggregate;
mod assign;
mod calls;
mod collections;
mod expr;
mod helpers;
mod inline;
mod loops;
mod maps;
mod stmt;
mod types;

use std::collections::HashMap;

use lunaria_syntax::{AstNode, Span};

use self::helpers::bind_param;
pub use self::types::build_struct_table;
use self::types::lower_type;
use super::expand::slot_ir_types;
use super::sem::{SemFunc, SemTerminator, SemType};
use super::{BlockId, LowerError, ValId};
use crate::checker::{CheckedProgram, FnId};
use crate::resolver::{LoadedModule, ModuleGraph};
use crate::types::{ModuleId, Type};

/// Unified lowered SSA value: 1 logical value = 1 `ValId` (`None` only for `Type::Unit`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LoweredVal {
    pub(super) val: Option<ValId>,
    pub(super) ty: Type,
}

impl LoweredVal {
    pub(super) fn new(val: ValId, ty: Type) -> Self {
        Self {
            val: Some(val),
            ty,
        }
    }

    pub(super) fn unit() -> Self {
        Self {
            val: None,
            ty: Type::Unit,
        }
    }

    pub(super) fn single(&self) -> Option<ValId> {
        self.val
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
    pub(super) func: SemFunc,
    pub(super) cur_bb: BlockId,
    pub(super) env: HashMap<String, LoweredVal>,
    pub(super) terminated: bool,
    pub(super) loops: Vec<LoopInfo>,
    pub(super) optimize: bool,
}

/// Lowers `fn_id` to `SemFunc`, or returns `Ok(None)` if it uses a construct
/// not supported by the SSA IR lowerer.
pub fn lower_function(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
    fn_id: FnId,
    file_id: Option<u32>,
) -> Result<Option<SemFunc>, LowerError> {
    lower_function_with_optimize(graph, checked, fn_id, file_id, true)
}

/// Lowers `fn_id` with explicit control over AST-level optimizations.
///
/// When `optimize == false`, leaf-call inlining is skipped; the resulting IR
/// still goes through the mandatory semantic ARC/expansion/regalloc/emit pipeline.
pub fn lower_function_with_optimize(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
    fn_id: FnId,
    file_id: Option<u32>,
    optimize: bool,
) -> Result<Option<SemFunc>, LowerError> {
    if !checked.structs.is_empty() {
        let structs = build_struct_table(checked);
        for s in &checked.structs {
            let total = slot_ir_types(&SemType::Struct(s.id), &structs).len();
            if total > 255 {
                return Err(LowerError::at(
                    s.id.module,
                    s.span,
                    format!("struct `{}` exceeds the 255-slot limit ({total} slots)", s.name),
                ));
            }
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

    let Some(ret_ty) = lower_type(&f.ret) else {
        return Ok(None);
    };

    let mut func = SemFunc::new(fn_id, f.name.clone(), ret_ty);
    let entry = func.new_block();

    let mut env: HashMap<String, LoweredVal> = HashMap::new();
    if let Some(rid) = receiver
        && let AstNode::Param {
            name,
            ..
        } = *module.arena.get(rid)
        && let Some(rty) = &f.receiver_type
    {
        let Some(ev) = bind_param(&mut func, rty) else {
            return Ok(None);
        };
        env.insert(module.interner.resolve(name).to_string(), ev);
    }
    for p in &f.params {
        let Some(ev) = bind_param(&mut func, &p.ty) else {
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
        let val = lowerer
            .emit_default_val(&ret_ty)
            .map_err(|msg| LowerError::at(lowerer.mod_id, lowerer.current_span, msg))?;
        lowerer.func.set_term(
            lowerer.cur_bb,
            SemTerminator::Return {
                val,
            },
        );
    }

    Ok(Some(lowerer.func))
}
