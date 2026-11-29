//! Loop statement lowering (`while`, `for`, `break`, `continue`) with explicit preheaders.

use std::collections::{HashMap, HashSet};

use lunaria_syntax::{AstId, AstNode, BinOp, Symbol};

use super::helpers::flatten_env_vars;
use super::types::lower_type;
use super::{EnvVal, LoopInfo, Lowerer};
use crate::ir::{BlockId, CmpOp, InstOp, IrType, Terminator, ValId};
use crate::types::Type;

struct ForElemLoad {
    binding_name: String,
    elem_ty: Type,
    arr: ValId,
    slice_meta: Option<ValId>,
    map_key: Option<(Type, String)>,
}

impl<'a> Lowerer<'a> {
    fn bind_loop_header_and_exit_params(
        &mut self,
        header_bb: BlockId,
        exit_bb: BlockId,
        loop_vars: &[String],
        header_env: &mut HashMap<String, EnvVal>,
    ) -> Vec<EnvVal> {
        let mut exit_env_vals = Vec::with_capacity(loop_vars.len());
        for k in loop_vars {
            match &self.env[k] {
                EnvVal::Scalar(v) => {
                    let ty = self.func.val_types[v.0 as usize];
                    let hp = self.func.add_block_param(header_bb, ty);
                    header_env.insert(k.clone(), EnvVal::Scalar(hp));
                    let ep = self.func.add_block_param(exit_bb, ty);
                    exit_env_vals.push(EnvVal::Scalar(ep));
                }
                EnvVal::Struct(vs) => {
                    let mut hps = Vec::with_capacity(vs.len());
                    let mut eps = Vec::with_capacity(vs.len());
                    for &v in vs {
                        let ty = self.func.val_types[v.0 as usize];
                        hps.push(self.func.add_block_param(header_bb, ty));
                        eps.push(self.func.add_block_param(exit_bb, ty));
                    }
                    header_env.insert(k.clone(), EnvVal::Struct(hps));
                    exit_env_vals.push(EnvVal::Struct(eps));
                }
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
            Terminator::Jump {
                target: preheader_bb,
                args: Vec::new(),
            },
        );

        let init_args = flatten_env_vars(&self.env, &loop_vars);
        self.func.set_term(
            preheader_bb,
            Terminator::Jump {
                target: header_bb,
                args: init_args,
            },
        );

        // Bind block params at header_bb (flattening EnvVal::Struct into scalar params).
        let mut header_env = self.env.clone();
        let exit_env_vals =
            self.bind_loop_header_and_exit_params(header_bb, exit_bb, &loop_vars, &mut header_env);

        self.cur_bb = header_bb;
        self.env = header_env;
        self.terminated = false;
        let Some(cond_val) = self.lower_expr(cond)? else {
            return Ok(false);
        };
        let exit_args = flatten_env_vars(&self.env, &loop_vars);
        self.func.set_term(
            self.cur_bb,
            Terminator::Branch {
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
            let back_args = flatten_env_vars(&self.env, &loop_vars);
            self.func.set_term(
                self.cur_bb,
                Terminator::Jump {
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
            let Some(start_val) = self.lower_expr(lhs)? else {
                return Ok(false);
            };
            let Some(end_val) = self.lower_expr(rhs)? else {
                return Ok(false);
            };
            let bname = self.module.interner.resolve(binding).to_string();
            let cmp_op = if op == BinOp::RangeInclusive {
                CmpOp::LeI64
            } else {
                CmpOp::LtI64
            };
            return self.lower_counted_for(bname, start_val, end_val, cmp_op, body, None);
        }

        // Array / Slice / Map loop (`for x in arr`, `for i, x in arr`, `for k, v in map`)
        let iter_ty = self.expr_type(iter);
        let (elem_ty, arr_val, slice_meta, map_key) = match iter_ty {
            Type::DynArray(elem) => {
                let Some(a) = self.lower_expr(iter)? else {
                    return Ok(false);
                };
                (*elem, a, None, None)
            }
            Type::Slice(elem) => {
                let Some(vs) = self.lower_struct_expr(iter)? else {
                    return Ok(false);
                };
                (*elem, vs[0], Some(vs[1]), None)
            }
            Type::Map(k, v) => {
                let Some(m) = self.lower_expr(iter)? else {
                    return Ok(false);
                };
                (*v, m, None, Some(*k))
            }
            _ => return Ok(false),
        };
        let start_val = self.emit_const_i64(0);
        let end_val = self
            .func
            .push_inst(
                self.cur_bb,
                Some(IrType::I64),
                InstOp::ArrayLen {
                    arr: arr_val,
                    slice_meta,
                },
            )
            .1
            .unwrap();
        let bname = self.module.interner.resolve(binding).to_string();
        let idx_name = index.map(|s| self.module.interner.resolve(s).to_string());
        let iv_name = if map_key.is_some() {
            "__for_map_idx".to_string()
        } else {
            idx_name.clone().unwrap_or_else(|| "__for_idx".to_string())
        };
        self.lower_counted_for(
            iv_name,
            start_val,
            end_val,
            CmpOp::LtI64,
            body,
            Some(ForElemLoad {
                binding_name: bname,
                elem_ty,
                arr: arr_val,
                slice_meta,
                map_key: map_key.zip(idx_name),
            }),
        )
    }

    fn lower_counted_for(
        &mut self,
        iv_name: String,
        start_val: ValId,
        end_val: ValId,
        cmp_op: CmpOp,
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
            Terminator::Jump {
                target: preheader_bb,
                args: Vec::new(),
            },
        );

        let mut init_args = vec![start_val];
        init_args.extend(flatten_env_vars(&self.env, &loop_vars));
        self.func.set_term(
            preheader_bb,
            Terminator::Jump {
                target: header_bb,
                args: init_args,
            },
        );

        let iv_param = self.func.add_block_param(header_bb, IrType::I64);
        let mut header_env = self.env.clone();
        header_env.insert(iv_name.clone(), EnvVal::Scalar(iv_param));
        let exit_env_vals =
            self.bind_loop_header_and_exit_params(header_bb, exit_bb, &loop_vars, &mut header_env);

        self.cur_bb = header_bb;
        self.env = header_env;
        self.terminated = false;
        let cond_val = self
            .func
            .push_inst(
                header_bb,
                Some(IrType::Bool),
                InstOp::Cmp {
                    op: cmp_op,
                    lhs: iv_param,
                    rhs: end_val,
                },
            )
            .1
            .unwrap();
        let exit_args = flatten_env_vars(&self.env, &loop_vars);
        self.func.set_term(
            header_bb,
            Terminator::Branch {
                cond: cond_val,
                then_bb: body_bb,
                then_args: Vec::new(),
                else_bb: exit_bb,
                else_args: exit_args,
            },
        );

        self.cur_bb = body_bb;
        self.terminated = false;
        let Some((elem_binding_name, map_key_binding)) =
            self.emit_for_elem_bindings(body_bb, iv_param, elem_load)
        else {
            return Ok(false);
        };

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
            iv_param,
            step_params,
            &iv_name,
            elem_binding_name,
            map_key_binding,
            loop_vars,
            exit_env_vals,
        );
        Ok(true)
    }

    fn add_loop_step_params(&mut self, step_bb: BlockId, loop_vars: &[String]) -> Vec<ValId> {
        let mut step_params = Vec::with_capacity(loop_vars.len());
        for k in loop_vars {
            match &self.env[k] {
                EnvVal::Scalar(v) => {
                    let ty = self.func.val_types[v.0 as usize];
                    step_params.push(self.func.add_block_param(step_bb, ty));
                }
                EnvVal::Struct(vs) => {
                    for &v in vs {
                        let ty = self.func.val_types[v.0 as usize];
                        step_params.push(self.func.add_block_param(step_bb, ty));
                    }
                }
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
        iv_name: &str,
        elem_binding_name: Option<String>,
        map_key_binding: Option<String>,
        loop_vars: Vec<String>,
        exit_env_vals: Vec<EnvVal>,
    ) {
        if !self.terminated {
            let step_args = flatten_env_vars(&self.env, &loop_vars);
            self.func.set_term(
                self.cur_bb,
                Terminator::Jump {
                    target: step_bb,
                    args: step_args,
                },
            );
        }
        let next_iv = self
            .func
            .push_inst(
                step_bb,
                Some(IrType::I64),
                InstOp::AddI64Imm {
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
            Terminator::Jump {
                target: header_bb,
                args: back_args,
            },
        );

        self.cur_bb = exit_bb;
        self.terminated = false;
        self.env.remove(iv_name);
        if let Some(bn) = elem_binding_name {
            self.env.remove(&bn);
        }
        if let Some(kn) = map_key_binding {
            self.env.remove(&kn);
        }
        for (k, ev) in loop_vars.into_iter().zip(exit_env_vals) {
            self.env.insert(k, ev);
        }
    }

    fn emit_for_elem_bindings(
        &mut self,
        body_bb: BlockId,
        iv_param: ValId,
        elem_load: Option<ForElemLoad>,
    ) -> Option<(Option<String>, Option<String>)> {
        let Some(ForElemLoad {
            binding_name,
            elem_ty,
            arr,
            slice_meta,
            map_key,
        }) = elem_load
        else {
            return Some((None, None));
        };

        let key_w = map_key.as_ref().map_or(0, |(kt, _)| self.type_slots(kt));
        let mut map_key_binding = None;
        if let Some((kt, kname)) = map_key {
            let kw = self.type_slots(&kt).max(1);
            let vs = self.emit_array_load(body_bb, arr, None, iv_param, 0, kw)?;
            let ev = if kw == 1 {
                EnvVal::Scalar(vs[0])
            } else {
                EnvVal::Struct(vs)
            };
            self.env.insert(kname.clone(), ev);
            map_key_binding = Some(kname);
        }

        let slots = self.type_slots(&elem_ty).max(1);
        if slots == 1 && slice_meta.is_none() && key_w == 0 {
            let et = lower_type(self.checked, &elem_ty).unwrap_or(IrType::I64);
            let v = self
                .func
                .push_inst(
                    body_bb,
                    Some(et),
                    InstOp::ArrGet1 {
                        arr,
                        idx: iv_param,
                    },
                )
                .1
                .unwrap();
            self.env.insert(binding_name.clone(), EnvVal::Scalar(v));
        } else {
            let vs = self.emit_array_load(body_bb, arr, slice_meta, iv_param, key_w, slots)?;
            let ev = if slots == 1 {
                EnvVal::Scalar(vs[0])
            } else {
                EnvVal::Struct(vs)
            };
            self.env.insert(binding_name.clone(), ev);
        }
        Some((Some(binding_name), map_key_binding))
    }

    pub(super) fn lower_break(&mut self) -> Result<bool, String> {
        let Some(lp) = self.loops.last() else {
            return Ok(false);
        };
        let args: Vec<ValId> =
            lp.loop_vars.iter().map(|k| self.env[k].as_scalar().unwrap()).collect();
        self.func.set_term(
            self.cur_bb,
            Terminator::Jump {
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
        let args: Vec<ValId> =
            lp.loop_vars.iter().map(|k| self.env[k].as_scalar().unwrap()).collect();
        self.func.set_term(
            self.cur_bb,
            Terminator::Jump {
                target: lp.header_bb,
                args,
            },
        );
        self.terminated = true;
        Ok(true)
    }
}
