//! Loop statement lowering (`while`, `for`, `break`, `continue`) with explicit preheaders.

use std::collections::{HashMap, HashSet};

use lunaria_syntax::{AstId, AstNode, BinOp, Symbol};

use super::helpers::collect_env_vars;
use super::types::lower_type;
use super::{LoopInfo, LoweredVal, Lowerer};
use crate::ir::sem::{SemOp, SemTerminator, SemType};
use crate::ir::{BlockId, CmpOp, ValId};
use crate::types::Type;

enum ForHeader {
    Counted {
        end_val: ValId,
        cmp_op: CmpOp,
    },
    Map {
        map: ValId,
    },
}

enum ForElemLoad {
    Array {
        binding_name: String,
        elem_ty: Type,
        arr: ValId,
    },
    Map {
        map: ValId,
        key_name: String,
        key_ty: Type,
        val_binding: Option<(String, Type)>,
    },
}

impl<'a> Lowerer<'a> {
    fn bind_loop_header_and_exit_params(
        &mut self,
        header_bb: BlockId,
        exit_bb: BlockId,
        loop_vars: &[String],
        header_env: &mut HashMap<String, LoweredVal>,
    ) -> Vec<LoweredVal> {
        let mut exit_env_vals = Vec::with_capacity(loop_vars.len());
        for k in loop_vars {
            let lv = &self.env[k];
            if let Some(v) = lv.val {
                let ty = self.func.val_types[v.0 as usize].clone();
                let hp = self.func.add_block_param(header_bb, ty.clone());
                let ep = self.func.add_block_param(exit_bb, ty);
                header_env.insert(k.clone(), LoweredVal::new(hp, lv.ty.clone()));
                exit_env_vals.push(LoweredVal::new(ep, lv.ty.clone()));
            } else {
                exit_env_vals.push(LoweredVal::unit());
            }
        }
        exit_env_vals
    }

    pub(super) fn lower_while(&mut self, cond: AstId, body: AstId) -> Result<bool, String> {
        // Find all outer variables mutated inside the loop body.
        let mut mutated = HashSet::new();
        self.collect_assigned_vars(body, &mut mutated);
        let mut loop_vars: Vec<String> =
            mutated.into_iter().filter(|k| self.env.contains_key(k)).collect();
        loop_vars.sort();

        // Dedicated preheader block (enables LICM/BCE hoisting).
        let preheader_bb = self.func.new_block();
        let header_bb = self.func.new_block();
        let body_bb = self.func.new_block();
        let exit_bb = self.func.new_block();

        self.func.set_term(
            self.cur_bb,
            SemTerminator::Jump {
                target: preheader_bb,
                args: Vec::new(),
            },
        );

        let init_args = collect_env_vars(&self.env, &loop_vars);
        self.func.set_term(
            preheader_bb,
            SemTerminator::Jump {
                target: header_bb,
                args: init_args,
            },
        );

        let mut header_env = self.env.clone();
        let exit_env_vals =
            self.bind_loop_header_and_exit_params(header_bb, exit_bb, &loop_vars, &mut header_env);

        self.cur_bb = header_bb;
        self.env = header_env;
        self.terminated = false;
        let Some(cond_val) = self.lower_scalar(cond)? else {
            return Ok(false);
        };
        let exit_args = collect_env_vars(&self.env, &loop_vars);
        self.func.set_term(
            self.cur_bb,
            SemTerminator::Branch {
                cond: cond_val,
                then_bb: body_bb,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: exit_args,
            },
        );

        self.loops.push(LoopInfo {
            header_bb,
            exit_bb,
            loop_vars: loop_vars.clone(),
        });
        self.cur_bb = body_bb;
        self.terminated = false;
        if !self.lower_stmt(body)? {
            return Ok(false);
        }
        self.loops.pop();

        if !self.terminated {
            let back_args = collect_env_vars(&self.env, &loop_vars);
            self.func.set_term(
                self.cur_bb,
                SemTerminator::Jump {
                    target: header_bb,
                    args: back_args,
                },
            );
        }

        self.cur_bb = exit_bb;
        self.terminated = false;
        for (k, ev) in loop_vars.into_iter().zip(exit_env_vals) {
            self.env.insert(k, ev);
        }
        Ok(true)
    }

    pub(super) fn lower_for(
        &mut self,
        binding: Symbol,
        index: Option<Symbol>,
        iter: AstId,
        body: AstId,
    ) -> Result<bool, String> {
        // Range loop (`for i in lo..hi` or `for i in lo..=hi`)
        if index.is_none()
            && let AstNode::Binary {
                op: op @ (BinOp::Range | BinOp::RangeInclusive),
                lhs,
                rhs,
            } = *self.module.arena.get(iter)
        {
            let Some(start_val) = self.lower_scalar(lhs)? else {
                return Ok(false);
            };
            let Some(end_val) = self.lower_scalar(rhs)? else {
                return Ok(false);
            };
            let bname = self.module.interner.resolve(binding).to_string();
            let cmp_op = if op == BinOp::RangeInclusive {
                CmpOp::LeI64
            } else {
                CmpOp::LtI64
            };
            return self.lower_counted_for(
                bname,
                start_val,
                ForHeader::Counted {
                    end_val,
                    cmp_op,
                },
                body,
                None,
            );
        }

        // Array / Slice / Map loop (`for x in arr`, `for i, x in arr`, `for k in map`, `for k, v in map`)
        let iter_ty = self.expr_type(iter);
        let bname = self.module.interner.resolve(binding).to_string();
        let idx_name = index.map(|s| self.module.interner.resolve(s).to_string());
        let start_val = self.emit_const_i64(0);
        if let Type::Map(k, v) = iter_ty {
            let Some(map) = self.lower_scalar(iter)? else {
                return Ok(false);
            };
            let (key_name, val_binding) = match idx_name {
                Some(kname) => (kname, Some((bname, *v))),
                None => (bname, None),
            };
            return self.lower_counted_for(
                "__for_map_idx".to_string(),
                start_val,
                ForHeader::Map {
                    map,
                },
                body,
                Some(ForElemLoad::Map {
                    map,
                    key_name,
                    key_ty: *k,
                    val_binding,
                }),
            );
        }
        let elem_ty = match iter_ty {
            Type::DynArray(elem) | Type::Slice(elem) => *elem,
            _ => return Ok(false),
        };
        let Some(arr_val) = self.lower_scalar(iter)? else {
            return Ok(false);
        };
        let end_val = self
            .func
            .push_inst(
                self.cur_bb,
                Some(SemType::I64),
                SemOp::ArrLen {
                    arr: arr_val,
                },
            )
            .1
            .unwrap();
        let iv_name = idx_name.unwrap_or_else(|| "__for_idx".to_string());
        self.lower_counted_for(
            iv_name,
            start_val,
            ForHeader::Counted {
                end_val,
                cmp_op: CmpOp::LtI64,
            },
            body,
            Some(ForElemLoad::Array {
                binding_name: bname,
                elem_ty,
                arr: arr_val,
            }),
        )
    }

    fn lower_counted_for(
        &mut self,
        iv_name: String,
        start_val: ValId,
        header: ForHeader,
        body: AstId,
        elem_load: Option<ForElemLoad>,
    ) -> Result<bool, String> {
        let mut mutated = HashSet::new();
        self.collect_assigned_vars(body, &mut mutated);
        let mut loop_vars: Vec<String> =
            mutated.into_iter().filter(|k| self.env.contains_key(k) && k != &iv_name).collect();
        loop_vars.sort();

        let preheader_bb = self.func.new_block();
        let header_bb = self.func.new_block();
        let body_bb = self.func.new_block();
        let step_bb = self.func.new_block();
        let exit_bb = self.func.new_block();

        self.func.set_term(
            self.cur_bb,
            SemTerminator::Jump {
                target: preheader_bb,
                args: Vec::new(),
            },
        );

        let mut init_args = vec![start_val];
        init_args.extend(collect_env_vars(&self.env, &loop_vars));
        self.func.set_term(
            preheader_bb,
            SemTerminator::Jump {
                target: header_bb,
                args: init_args,
            },
        );

        let saved_iv = self.env.get(&iv_name).cloned();
        let iv_param = self.func.add_block_param(header_bb, SemType::I64);
        let mut header_env = self.env.clone();
        header_env.insert(iv_name.clone(), LoweredVal::new(iv_param, Type::I64));
        let exit_env_vals =
            self.bind_loop_header_and_exit_params(header_bb, exit_bb, &loop_vars, &mut header_env);

        self.cur_bb = header_bb;
        self.env = header_env;
        self.terminated = false;
        let (slot_val, cond_val) = match header {
            ForHeader::Counted {
                end_val,
                cmp_op,
            } => {
                let cond = self
                    .func
                    .push_inst(
                        header_bb,
                        Some(SemType::Bool),
                        SemOp::Cmp {
                            op: cmp_op,
                            lhs: iv_param,
                            rhs: end_val,
                        },
                    )
                    .1
                    .unwrap();
                (iv_param, cond)
            }
            ForHeader::Map {
                map,
            } => {
                let slot = self
                    .func
                    .push_inst(
                        header_bb,
                        Some(SemType::I64),
                        SemOp::MapNext {
                            map,
                            cursor: iv_param,
                        },
                    )
                    .1
                    .unwrap();
                let neg1 = self.emit_const_i64(-1);
                let cond = self
                    .func
                    .push_inst(
                        header_bb,
                        Some(SemType::Bool),
                        SemOp::Cmp {
                            op: CmpOp::Ne,
                            lhs: slot,
                            rhs: neg1,
                        },
                    )
                    .1
                    .unwrap();
                (slot, cond)
            }
        };
        let exit_args = collect_env_vars(&self.env, &loop_vars);
        self.func.set_term(
            header_bb,
            SemTerminator::Branch {
                cond: cond_val,
                then_bb: body_bb,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: exit_args,
            },
        );

        self.cur_bb = body_bb;
        self.terminated = false;
        let pre_elem_env = self.env.clone();
        let Some((elem_binding_name, map_key_binding)) =
            self.emit_for_elem_bindings(body_bb, slot_val, elem_load)
        else {
            return Ok(false);
        };
        let mut shadowed_bindings = vec![(iv_name.clone(), saved_iv)];
        if let Some(bn) = elem_binding_name {
            let prev = pre_elem_env.get(&bn).cloned();
            shadowed_bindings.push((bn, prev));
        }
        if let Some(kn) = map_key_binding {
            let prev = pre_elem_env.get(&kn).cloned();
            shadowed_bindings.push((kn, prev));
        }

        let step_params = self.add_loop_step_params(step_bb, &loop_vars);

        self.loops.push(LoopInfo {
            header_bb: step_bb,
            exit_bb,
            loop_vars: loop_vars.clone(),
        });
        if !self.lower_stmt(body)? {
            self.loops.pop();
            return Ok(false);
        }
        self.loops.pop();

        self.finish_for_loop(
            header_bb,
            step_bb,
            exit_bb,
            slot_val,
            step_params,
            shadowed_bindings,
            loop_vars,
            exit_env_vals,
        );
        Ok(true)
    }

    fn add_loop_step_params(&mut self, step_bb: BlockId, loop_vars: &[String]) -> Vec<ValId> {
        let mut step_params = Vec::with_capacity(loop_vars.len());
        for k in loop_vars {
            if let Some(v) = self.env[k].val {
                let ty = self.func.val_types[v.0 as usize].clone();
                step_params.push(self.func.add_block_param(step_bb, ty));
            }
        }
        step_params
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_for_loop(
        &mut self,
        header_bb: BlockId,
        step_bb: BlockId,
        exit_bb: BlockId,
        iv_param: ValId,
        step_params: Vec<ValId>,
        shadowed_bindings: Vec<(String, Option<LoweredVal>)>,
        loop_vars: Vec<String>,
        exit_env_vals: Vec<LoweredVal>,
    ) {
        if !self.terminated {
            let step_args = collect_env_vars(&self.env, &loop_vars);
            self.func.set_term(
                self.cur_bb,
                SemTerminator::Jump {
                    target: step_bb,
                    args: step_args,
                },
            );
        }
        let next_iv = self
            .func
            .push_inst(
                step_bb,
                Some(SemType::I64),
                SemOp::AddI64Imm {
                    lhs: iv_param,
                    imm: 1,
                },
            )
            .1
            .unwrap();
        let mut back_args = vec![next_iv];
        back_args.extend(step_params);
        self.func.set_term(
            step_bb,
            SemTerminator::Jump {
                target: header_bb,
                args: back_args,
            },
        );

        self.cur_bb = exit_bb;
        self.terminated = false;
        for (name, prev) in shadowed_bindings {
            match prev {
                Some(lv) => {
                    self.env.insert(name, lv);
                }
                None => {
                    self.env.remove(&name);
                }
            }
        }
        for (k, ev) in loop_vars.into_iter().zip(exit_env_vals) {
            self.env.insert(k, ev);
        }
    }

    fn emit_for_elem_bindings(
        &mut self,
        body_bb: BlockId,
        slot_val: ValId,
        elem_load: Option<ForElemLoad>,
    ) -> Option<(Option<String>, Option<String>)> {
        let Some(load) = elem_load else {
            return Some((None, None));
        };

        match load {
            ForElemLoad::Array {
                binding_name,
                elem_ty,
                arr,
            } => {
                let et = lower_type(&elem_ty)?;
                let v = self
                    .func
                    .push_inst(
                        body_bb,
                        Some(et),
                        SemOp::ArrGet {
                            arr,
                            idx: slot_val,
                        },
                    )
                    .1
                    .unwrap();
                self.env.insert(binding_name.clone(), LoweredVal::new(v, elem_ty));
                Some((Some(binding_name), None))
            }
            ForElemLoad::Map {
                map,
                key_name,
                key_ty,
                val_binding,
            } => {
                let kt = lower_type(&key_ty)?;
                let kv = self
                    .func
                    .push_inst(
                        body_bb,
                        Some(kt),
                        SemOp::MapEntryKey {
                            map,
                            entry_idx: slot_val,
                        },
                    )
                    .1
                    .unwrap();
                self.env.insert(key_name.clone(), LoweredVal::new(kv, key_ty));
                let val_name = if let Some((vname, val_ty)) = val_binding {
                    let vt = lower_type(&val_ty)?;
                    let vv = self
                        .func
                        .push_inst(
                            body_bb,
                            Some(vt),
                            SemOp::MapEntryVal {
                                map,
                                entry_idx: slot_val,
                            },
                        )
                        .1
                        .unwrap();
                    self.env.insert(vname.clone(), LoweredVal::new(vv, val_ty));
                    Some(vname)
                } else {
                    None
                };
                Some((val_name, Some(key_name)))
            }
        }
    }

    pub(super) fn lower_break(&mut self) -> Result<bool, String> {
        let Some(lp) = self.loops.last() else {
            return Ok(false);
        };
        let args = collect_env_vars(&self.env, &lp.loop_vars);
        self.func.set_term(
            self.cur_bb,
            SemTerminator::Jump {
                target: lp.exit_bb,
                args,
            },
        );
        self.terminated = true;
        Ok(true)
    }

    pub(super) fn lower_continue(&mut self) -> Result<bool, String> {
        let Some(lp) = self.loops.last() else {
            return Ok(false);
        };
        let args = collect_env_vars(&self.env, &lp.loop_vars);
        self.func.set_term(
            self.cur_bb,
            SemTerminator::Jump {
                target: lp.header_bb,
                args,
            },
        );
        self.terminated = true;
        Ok(true)
    }
}
