//! Arena POD isolation (Pass 3) and transitive call-graph capability guards (Pass 5).

use std::collections::HashSet;

use lunaria_syntax::CapabilityKind;

use super::{FnId, FnInfo, StructInfo, TypeChecker};
use crate::types::StructKind;

impl<'a> TypeChecker<'a> {
    /// Pass 3: Enforce Arena POD isolation rules on struct definitions.
    pub(super) fn check_arena_pod_isolation(&mut self) {
        let structs_snapshot: Vec<StructInfo> = self.program.structs.clone();
        for s in &structs_snapshot {
            match s.kind {
                StructKind::Arena => {
                    for f in &s.fields {
                        if f.ty.is_arc_managed() {
                            self.err(
                                s.id.module,
                                "E3101",
                                format!(
                                    "arena struct `{}` field `{}` has ARC-managed type `{}`; arena structs must be POD",
                                    s.name, f.name, f.ty
                                ),
                                f.span,
                            );
                        }
                    }
                }
                StructKind::Ref => {
                    for f in &s.fields {
                        if f.ty.is_arena_type() {
                            self.err(
                                s.id.module,
                                "E3102",
                                format!(
                                    "ref struct `{}` field `{}` holds arena type `{}`; arena values must not escape into persistent ref structs",
                                    s.name, f.name, f.ty
                                ),
                                f.span,
                            );
                        }
                    }
                }
                StructKind::Value => {}
            }
        }
    }

    /// Pass 5: Transitive call-graph capability guard enforcement.
    pub(super) fn check_capability_guards(&mut self) {
        let n = self.program.functions.len();
        for idx in 0..n {
            let fn_id = FnId(idx);
            let caps = self.program.functions[idx].caps.clone();
            if caps.is_empty() {
                continue;
            }
            let reachable = self.reachable_functions(fn_id);
            let mod_id = self.program.functions[idx].module;
            let fn_name = self.program.functions[idx].name.clone();
            let span = self.program.functions[idx].span;

            if caps.contains(&CapabilityKind::NoAlloc)
                && let Some(offender) =
                    self.find_reachable_violation(&reachable, None, |tf| tf.direct_alloc)
            {
                self.err(
                    mod_id,
                    "E3201",
                    format!(
                        "`@no_alloc` function `{fn_name}` performs or transitively calls heap/ARC allocation in `{offender}`"
                    ),
                    span,
                );
            }

            if caps.contains(&CapabilityKind::ReadonlyAppend)
                && let Some(offender) =
                    self.find_reachable_violation(&reachable, Some(fn_id), |tf| {
                        tf.has_cap(CapabilityKind::Transactional)
                    })
            {
                self.err(
                    mod_id,
                    "E3202",
                    format!(
                        "`@readonly_append` function `{fn_name}` cannot call `@transactional` function `{offender}`"
                    ),
                    span,
                );
            }

            if caps.contains(&CapabilityKind::Sandbox)
                && let Some(offender) =
                    self.find_reachable_violation(&reachable, None, |tf| tf.direct_host_io)
            {
                self.err(
                    mod_id,
                    "E3203",
                    format!(
                        "`@sandbox` function `{fn_name}` cannot call forbidden host/IO function `{offender}`"
                    ),
                    span,
                );
            }
        }
    }

    fn find_reachable_violation(
        &self,
        reachable: &[FnId],
        skip: Option<FnId>,
        predicate: impl Fn(&FnInfo) -> bool,
    ) -> Option<String> {
        for &target in reachable {
            if skip == Some(target) {
                continue;
            }
            let tf = &self.program.functions[target.0];
            if predicate(tf) {
                return Some(tf.name.clone());
            }
        }
        None
    }

    fn reachable_functions(&self, start: FnId) -> Vec<FnId> {
        let mut visited = HashSet::new();
        let mut stack = vec![start];
        let mut out = Vec::new();
        while let Some(curr) = stack.pop() {
            if visited.insert(curr) {
                out.push(curr);
                for &callee in &self.program.functions[curr.0].callees {
                    if !visited.contains(&callee) {
                        stack.push(callee);
                    }
                }
            }
        }
        out
    }
}
