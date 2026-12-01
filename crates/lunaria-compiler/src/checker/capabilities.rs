//! Arena POD isolation (Pass 3) and transitive call-graph capability guards (Pass 5).

use std::collections::HashSet;

use lunaria_syntax::CapabilityKind;

use super::{FnId, FnInfo, StructInfo, TypeChecker};
use crate::types::{StructKind, Type};

impl<'a> TypeChecker<'a> {
    /// Pass 3: Enforce Arena POD isolation rules on struct definitions.
    pub(super) fn check_arena_pod_isolation(&mut self) {
        let structs_snapshot: Vec<StructInfo> = self.program.structs.clone();
        for s in &structs_snapshot {
            for f in &s.fields {
                if s.kind == StructKind::Value && self.has_recursive_layout(&f.ty, s.id) {
                    self.err(
                        s.id.module,
                        "E3105",
                        format!("struct `{}` embeds itself inline", s.name),
                        f.span,
                    );
                }
                let diag = match s.kind {
                    StructKind::Arena if !self.arena_payload_is_pod(&f.ty) => Some((
                        "E3101",
                        format!(
                            "arena struct `{}` field `{}` has ARC-managed type `{}`; arena structs must be POD",
                            s.name, f.name, f.ty
                        ),
                    )),
                    StructKind::Ref if self.contains_type(&f.ty, Type::is_arena_type) => Some((
                        "E3102",
                        format!(
                            "ref struct `{}` field `{}` holds arena type `{}`; arena values must not escape into persistent ref structs",
                            s.name, f.name, f.ty
                        ),
                    )),
                    _ => None,
                };
                if let Some((code, msg)) = diag {
                    self.err(s.id.module, code, msg, f.span);
                }
            }
        }
    }

    pub(super) fn arena_payload_is_pod(&self, ty: &Type) -> bool {
        !self.contains_type(ty, |field| !field.is_arena_pod() || matches!(field, Type::Slice(_)))
    }

    fn has_recursive_layout(&self, ty: &Type, id: crate::types::TypeDefId) -> bool {
        let mut pending = vec![ty];
        let mut visited = HashSet::new();
        while let Some(field) = pending.pop() {
            match field {
                Type::Struct(target) if *target == id => return true,
                Type::Struct(target) if visited.insert(*target) => {
                    if let Some(info) = self.program.get_struct(*target) {
                        pending.extend(info.fields.iter().map(|field| &field.ty));
                    }
                }
                Type::Optional(inner) => pending.push(inner),
                _ => {}
            }
        }
        false
    }

    /// Pass 5: Transitive call-graph capability guard enforcement.
    pub(super) fn check_capability_guards(&mut self) {
        type Rule = (CapabilityKind, bool, &'static str, &'static str, fn(&FnInfo) -> bool);
        const RULES: &[Rule] = &[
            (
                CapabilityKind::NoAlloc,
                false,
                "E3201",
                "`@no_alloc` function `{fn_name}` performs or transitively calls heap/ARC allocation in `{offender}`",
                |tf| tf.direct_alloc,
            ),
            (
                CapabilityKind::ReadonlyAppend,
                true,
                "E3202",
                "`@readonly_append` function `{fn_name}` cannot call `@transactional` function `{offender}`",
                |tf| tf.has_cap(CapabilityKind::Transactional),
            ),
            (
                CapabilityKind::Sandbox,
                false,
                "E3203",
                "`@sandbox` function `{fn_name}` cannot call forbidden host/IO function `{offender}`",
                |tf| tf.direct_host_io,
            ),
        ];

        for idx in 0..self.program.functions.len() {
            let fn_id = FnId(idx);
            let f = &self.program.functions[idx];
            if f.caps.is_empty() {
                continue;
            }
            let (caps, mod_id, fn_name, span) = (f.caps.clone(), f.module, f.name.clone(), f.span);
            let reachable = self.reachable_functions(fn_id);

            for &(cap, skip_self, code, tmpl, pred) in RULES {
                if caps.contains(&cap)
                    && let Some(offender) =
                        self.find_reachable_violation(&reachable, skip_self.then_some(fn_id), pred)
                {
                    let msg = tmpl.replace("{fn_name}", &fn_name).replace("{offender}", &offender);
                    self.err(mod_id, code, msg, span);
                }
            }
        }
    }

    fn find_reachable_violation(
        &self,
        reachable: &[FnId],
        skip: Option<FnId>,
        pred: fn(&FnInfo) -> bool,
    ) -> Option<String> {
        reachable.iter().filter(|&&t| skip != Some(t)).find_map(|&t| {
            let tf = &self.program.functions[t.0];
            pred(tf).then(|| tf.name.clone())
        })
    }

    fn reachable_functions(&self, start: FnId) -> Vec<FnId> {
        let (mut visited, mut stack, mut out) = (HashSet::new(), vec![start], Vec::new());
        while let Some(curr) = stack.pop() {
            if visited.insert(curr) {
                out.push(curr);
                stack.extend(
                    self.program.functions[curr.0]
                        .callees
                        .iter()
                        .copied()
                        .filter(|c| !visited.contains(c)),
                );
            }
        }
        out
    }
}
