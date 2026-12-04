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
mod loops;
mod maps;
mod stmt;
mod types;

use std::collections::BTreeMap;

use lunaria_syntax::{AstNode, Span};

use self::helpers::bind_param;
pub use self::types::build_struct_table;
use self::types::lower_type;
use super::expand::slot_ir_types;
use super::sem::{SemFunc, SemTerminator, SemType};
use super::{BlockId, LowerError, ValId};
use crate::checker::{CheckedProgram, FnId, LocalId};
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
    pub(super) loop_vars: Vec<LocalId>,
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
    pub(super) env: BTreeMap<LocalId, LoweredVal>,
    pub(super) terminated: bool,
    pub(super) loops: Vec<LoopInfo>,
}

/// Lowers `fn_id` to `SemFunc`, or returns `Ok(None)` if it uses a construct
/// not supported by the SSA IR lowerer.
pub fn lower_function(
    graph: &ModuleGraph,
    checked: &CheckedProgram,
    fn_id: FnId,
    file_id: Option<u32>,
) -> Result<Option<SemFunc>, LowerError> {
    if !checked.structs.is_empty() {
        let structs = build_struct_table(checked)?;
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
        params,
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

    let mut env: BTreeMap<LocalId, LoweredVal> = BTreeMap::new();
    if let Some(rid) = receiver
        && let Some(rty) = &f.receiver_type
    {
        let lid = *checked
            .decl_locals
            .get(&(f.module, rid))
            .ok_or_else(|| LowerError::at(f.module, f.span, "missing LocalId for receiver"))?;
        let Some(ev) = bind_param(&mut func, rty) else {
            return Ok(None);
        };
        env.insert(lid, ev);
    }
    let param_ids = module.arena.slice(params);
    for (p, &pid) in f.params.iter().zip(param_ids.iter()) {
        let lid = *checked.decl_locals.get(&(f.module, pid)).ok_or_else(|| {
            LowerError::at(f.module, f.span, format!("missing LocalId for parameter `{}`", p.name))
        })?;
        let Some(ev) = bind_param(&mut func, &p.ty) else {
            return Ok(None);
        };
        env.insert(lid, ev);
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
