//! Typed Semantic SSA IR (`SemFunc`): 1 logical value = 1 `ValId`.
//!
//! `SemFunc` sits above `IrFunc`: values of any `SemType` (including 2-slot `str` /
//! slices, value structs, and `?T` optionals) are represented as a single `ValId`,
//! and ARC lifetime operations (`RetainVal` / `DropVal`) are expressed at the
//! semantic-value level before slot expansion (`ir::expand::expand_slots`).

use std::collections::HashMap;

use lunaria_syntax::BinOp;

use crate::checker::FnId;
use crate::ir::{BlockId, CmpOp, DEF_PARAM, InstId, ValId};
use crate::types::{StructKind, TypeDefId};

/// Semantic definition of a `struct`, `ref struct`, or `arena struct`.
#[derive(Clone, Debug)]
pub struct SemStructDef {
    pub fields: Vec<SemType>,
    pub kind: StructKind,
}

/// Table of semantic struct definitions indexed by `TypeDefId`.
pub type SemStructTable = HashMap<TypeDefId, SemStructDef>;

/// Semantic type of a single `ValId` in [`SemFunc`].
#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub enum SemType {
    Unit,
    Bool,
    I64,
    U64,
    F64,
    Str,
    FmtBuf,
    DynArray(Box<SemType>),
    Slice(Box<SemType>),
    Map {
        key: Box<SemType>,
        val: Box<SemType>,
    },
    RefStruct(TypeDefId),
    ArenaStruct(TypeDefId),
    Struct(TypeDefId),
    Optional(Box<SemType>),
}

impl SemType {
    /// Returns `true` if values of this type own ARC-managed heap or string resources.
    pub fn needs_arc(&self, structs: &SemStructTable) -> bool {
        match self {
            Self::Str
            | Self::DynArray(_)
            | Self::Slice(_)
            | Self::Map {
                ..
            }
            | Self::RefStruct(_) => true,
            Self::Optional(inner) => inner.needs_arc(structs),
            Self::Struct(def) => {
                structs.get(def).is_some_and(|s| s.fields.iter().any(|f| f.needs_arc(structs)))
            }
            Self::Unit
            | Self::Bool
            | Self::I64
            | Self::U64
            | Self::F64
            | Self::FmtBuf
            | Self::ArenaStruct(_) => false,
        }
    }
}

/// Typed semantic SSA instruction operation.
#[derive(Clone, Debug)]
pub enum SemOp {
    ConstI64(i64),
    ConstU64(u64),
    ConstF64(u64),
    ConstBool(bool),
    ConstNull,
    Copy(ValId),

    BinOp {
        op: BinOp,
        lhs: ValId,
        rhs: ValId,
    },
    AddI64Imm {
        lhs: ValId,
        imm: i8,
    },
    Neg {
        val: ValId,
    },
    BitNot(ValId),
    Not(ValId),
    Cast {
        val: ValId,
        kind: u8,
    },
    Cmp {
        op: CmpOp,
        lhs: ValId,
        rhs: ValId,
    },

    // --- Optionals ---
    OptNone,
    OptSome(ValId),
    OptIsSome(ValId),
    OptUnwrap(ValId),

    // --- Value, Ref, and Arena Structs ---
    StructMake {
        def: TypeDefId,
        fields: Vec<ValId>,
    },
    FieldGet {
        base: ValId,
        field_idx: usize,
    },
    FieldSet {
        base: ValId,
        field_idx: usize,
        val: ValId,
    },
    RefMake {
        def: TypeDefId,
        fields: Vec<ValId>,
    },
    RefFieldGet {
        obj: ValId,
        field_idx: usize,
    },
    RefFieldSet {
        obj: ValId,
        field_idx: usize,
        val: ValId,
    },
    ArenaMake {
        def: TypeDefId,
        fields: Vec<ValId>,
    },
    ArenaFieldGet {
        ptr: ValId,
        field_idx: usize,
    },
    ArenaFieldSet {
        ptr: ValId,
        field_idx: usize,
        val: ValId,
    },

    // --- Arrays & Slices ---
    ArrNew {
        elem_ty: SemType,
    },
    ArrPush {
        arr: ValId,
        val: ValId,
    },
    ArrLen {
        arr: ValId,
    },
    ArrGet {
        arr: ValId,
        idx: ValId,
    },
    ArrSet {
        arr: ValId,
        idx: ValId,
        val: ValId,
    },
    ArrFieldGet {
        arr: ValId,
        idx: ValId,
        field_path: Vec<usize>,
    },
    ArrFieldSet {
        arr: ValId,
        idx: ValId,
        field_path: Vec<usize>,
        val: ValId,
    },
    ArrSlice {
        arr: ValId,
        lo: Option<ValId>,
        hi: Option<ValId>,
        flags: u8,
    },

    // --- Maps ---
    MapNew {
        key_ty: SemType,
        val_ty: SemType,
    },
    MapLen {
        map: ValId,
    },
    MapGet {
        map: ValId,
        key: ValId,
    },
    MapIndex {
        map: ValId,
        key: ValId,
    },
    MapSet {
        map: ValId,
        key: ValId,
        val: ValId,
    },
    MapNext {
        map: ValId,
        cursor: ValId,
    },
    MapEntryKey {
        map: ValId,
        entry_idx: ValId,
    },
    MapEntryVal {
        map: ValId,
        entry_idx: ValId,
    },

    // --- Strings & Formatting ---
    LoadStr {
        text: String,
    },
    CmpEqStr {
        lhs: ValId,
        rhs: ValId,
    },
    StrLen(ValId),
    StrConcat {
        lhs: ValId,
        rhs: ValId,
    },
    StrSlice {
        src: ValId,
        start: ValId,
        end: ValId,
    },
    FmtNew,
    FmtPush {
        buf: ValId,
        val: ValId,
        kind: u8,
        spec_packed: u32,
    },
    FmtFinish {
        buf: ValId,
    },

    // --- Calls ---
    Call {
        callee: FnId,
        args: Vec<ValId>,
    },
    CallHost {
        name: String,
        args: Vec<ValId>,
    },

    // --- Semantic ARC ---
    RetainVal(ValId),
    DropVal(ValId),

    // --- Context stack ---
    CtxPush(ValId),
    CtxPop,

    Nop,
}

macro_rules! visit_sem_uses {
    ($op:expr, $f:expr) => {
        match $op {
            SemOp::ConstI64(_)
            | SemOp::ConstU64(_)
            | SemOp::ConstF64(_)
            | SemOp::ConstBool(_)
            | SemOp::ConstNull
            | SemOp::OptNone
            | SemOp::ArrNew {
                ..
            }
            | SemOp::MapNew {
                ..
            }
            | SemOp::LoadStr {
                ..
            }
            | SemOp::FmtNew
            | SemOp::CtxPop
            | SemOp::Nop => {}
            SemOp::Copy(v)
            | SemOp::AddI64Imm {
                lhs: v,
                ..
            }
            | SemOp::Neg {
                val: v,
            }
            | SemOp::BitNot(v)
            | SemOp::Not(v)
            | SemOp::Cast {
                val: v,
                ..
            }
            | SemOp::OptSome(v)
            | SemOp::OptIsSome(v)
            | SemOp::OptUnwrap(v)
            | SemOp::FieldGet {
                base: v,
                ..
            }
            | SemOp::RefFieldGet {
                obj: v,
                ..
            }
            | SemOp::ArenaFieldGet {
                ptr: v,
                ..
            }
            | SemOp::ArrLen {
                arr: v,
            }
            | SemOp::MapLen {
                map: v,
            }
            | SemOp::StrLen(v)
            | SemOp::FmtFinish {
                buf: v,
            }
            | SemOp::RetainVal(v)
            | SemOp::DropVal(v)
            | SemOp::CtxPush(v) => ($f)(v),
            SemOp::BinOp {
                lhs: a,
                rhs: b,
                ..
            }
            | SemOp::Cmp {
                lhs: a,
                rhs: b,
                ..
            }
            | SemOp::FieldSet {
                base: a,
                val: b,
                ..
            }
            | SemOp::RefFieldSet {
                obj: a,
                val: b,
                ..
            }
            | SemOp::ArenaFieldSet {
                ptr: a,
                val: b,
                ..
            }
            | SemOp::ArrPush {
                arr: a,
                val: b,
            }
            | SemOp::ArrGet {
                arr: a,
                idx: b,
            }
            | SemOp::ArrFieldGet {
                arr: a,
                idx: b,
                ..
            }
            | SemOp::MapGet {
                map: a,
                key: b,
            }
            | SemOp::MapIndex {
                map: a,
                key: b,
            }
            | SemOp::MapNext {
                map: a,
                cursor: b,
            }
            | SemOp::MapEntryKey {
                map: a,
                entry_idx: b,
            }
            | SemOp::MapEntryVal {
                map: a,
                entry_idx: b,
            }
            | SemOp::CmpEqStr {
                lhs: a,
                rhs: b,
            }
            | SemOp::StrConcat {
                lhs: a,
                rhs: b,
            }
            | SemOp::FmtPush {
                buf: a,
                val: b,
                ..
            } => {
                ($f)(a);
                ($f)(b);
            }
            SemOp::ArrSet {
                arr: a,
                idx: b,
                val: c,
            }
            | SemOp::ArrFieldSet {
                arr: a,
                idx: b,
                val: c,
                ..
            }
            | SemOp::MapSet {
                map: a,
                key: b,
                val: c,
            }
            | SemOp::StrSlice {
                src: a,
                start: b,
                end: c,
            } => {
                ($f)(a);
                ($f)(b);
                ($f)(c);
            }
            SemOp::ArrSlice {
                arr,
                lo,
                hi,
                ..
            } => {
                ($f)(arr);
                if let Some(l) = lo {
                    ($f)(l);
                }
                if let Some(h) = hi {
                    ($f)(h);
                }
            }
            SemOp::StructMake {
                fields: vs,
                ..
            }
            | SemOp::RefMake {
                fields: vs,
                ..
            }
            | SemOp::ArenaMake {
                fields: vs,
                ..
            }
            | SemOp::Call {
                args: vs,
                ..
            }
            | SemOp::CallHost {
                args: vs,
                ..
            } => {
                for v in vs {
                    ($f)(v);
                }
            }
        }
    };
}

impl SemOp {
    /// Visits every `ValId` read by this instruction.
    pub fn for_each_use(&self, mut f: impl FnMut(ValId)) {
        visit_sem_uses!(self, |v: &ValId| f(*v));
    }

    /// Visits every `ValId` read by this instruction mutably.
    pub fn for_each_use_mut(&mut self, mut f: impl FnMut(&mut ValId)) {
        visit_sem_uses!(self, f);
    }
}

/// A single semantic SSA instruction.
#[derive(Clone, Debug)]
pub struct SemInst {
    pub result: Option<ValId>,
    pub op: SemOp,
}

/// Semantic block terminator.
#[derive(Clone, Debug)]
pub enum SemTerminator {
    Jump {
        target: BlockId,
        args: Vec<ValId>,
    },
    Branch {
        cond: ValId,
        then_bb: BlockId,
        then_args: Vec<ValId>,
        else_bb: BlockId,
        else_args: Vec<ValId>,
    },
    Return {
        val: Option<ValId>,
    },
    Unreachable,
}

impl SemTerminator {
    /// CFG successors in declaration order, ignoring edge arguments.
    pub fn successors(&self) -> impl Iterator<Item = BlockId> + '_ {
        let (first, second) = match self {
            Self::Jump {
                target,
                ..
            } => (Some(*target), None),
            Self::Branch {
                then_bb,
                else_bb,
                ..
            } => (Some(*then_bb), Some(*else_bb)),
            Self::Return {
                ..
            }
            | Self::Unreachable => (None, None),
        };
        first.into_iter().chain(second)
    }

    /// Visits every `ValId` read by this terminator.
    pub fn for_each_use(&self, mut f: impl FnMut(ValId)) {
        match self {
            Self::Jump {
                args,
                ..
            } => args.iter().copied().for_each(f),
            Self::Branch {
                cond,
                then_args,
                else_args,
                ..
            } => {
                f(*cond);
                then_args.iter().copied().for_each(&mut f);
                else_args.iter().copied().for_each(f);
            }
            Self::Return {
                val,
            } => {
                if let Some(v) = val {
                    f(*v);
                }
            }
            Self::Unreachable => {}
        }
    }

    /// Visits every `ValId` read by this terminator mutably.
    pub fn for_each_use_mut(&mut self, mut f: impl FnMut(&mut ValId)) {
        match self {
            Self::Jump {
                args,
                ..
            } => args.iter_mut().for_each(f),
            Self::Branch {
                cond,
                then_args,
                else_args,
                ..
            } => {
                f(cond);
                then_args.iter_mut().for_each(&mut f);
                else_args.iter_mut().for_each(f);
            }
            Self::Return {
                val,
            } => {
                if let Some(v) = val {
                    f(v);
                }
            }
            Self::Unreachable => {}
        }
    }
}

/// A basic block in [`SemFunc`].
#[derive(Clone, Debug)]
pub struct SemBlock {
    pub params: Vec<ValId>,
    pub insts: Vec<InstId>,
    pub term: SemTerminator,
    pub preds: Vec<BlockId>,
}

/// Function-level typed semantic SSA IR (`1 logical value = 1 ValId`).
#[derive(Clone, Debug)]
pub struct SemFunc {
    pub fn_id: FnId,
    pub name: String,
    /// `(ValId, SemType, owned)` — params are borrowed (`owned = false`) by default.
    pub params: Vec<(ValId, SemType, bool)>,
    pub ret_ty: SemType,
    pub blocks: Vec<SemBlock>,
    pub insts: Vec<SemInst>,
    pub inst_locs: Vec<Option<(u32, u32)>>,
    pub cur_loc: Option<(u32, u32)>,
    pub val_types: Vec<SemType>,
    pub val_defs: Vec<InstId>,
}

impl SemFunc {
    pub fn new(fn_id: FnId, name: String, ret_ty: SemType) -> Self {
        Self {
            fn_id,
            name,
            params: Vec::new(),
            ret_ty,
            blocks: Vec::new(),
            insts: Vec::new(),
            inst_locs: Vec::new(),
            cur_loc: None,
            val_types: Vec::new(),
            val_defs: Vec::new(),
        }
    }

    pub fn new_block(&mut self) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(SemBlock {
            params: Vec::new(),
            insts: Vec::new(),
            term: SemTerminator::Unreachable,
            preds: Vec::new(),
        });
        id
    }

    pub fn new_val(&mut self, ty: SemType, def: InstId) -> ValId {
        let id = ValId(self.val_types.len() as u32);
        self.val_types.push(ty);
        self.val_defs.push(def);
        id
    }

    pub fn add_block_param(&mut self, bb: BlockId, ty: SemType) -> ValId {
        let v = self.new_val(ty, DEF_PARAM);
        self.blocks[bb.0 as usize].params.push(v);
        v
    }

    pub fn push_inst(
        &mut self,
        bb: BlockId,
        ty: Option<SemType>,
        op: SemOp,
    ) -> (InstId, Option<ValId>) {
        let iid = InstId(self.insts.len() as u32);
        let result = ty.map(|t| self.new_val(t, iid));
        self.insts.push(SemInst {
            result,
            op,
        });
        self.inst_locs.push(self.cur_loc);
        self.blocks[bb.0 as usize].insts.push(iid);
        (iid, result)
    }

    pub fn set_term(&mut self, bb: BlockId, term: SemTerminator) {
        self.blocks[bb.0 as usize].term = term;
    }

    /// Recomputes `preds` for all blocks from terminators.
    pub fn recompute_preds(&mut self) {
        for b in &mut self.blocks {
            b.preds.clear();
        }
        let n = self.blocks.len();
        let edges: Vec<(BlockId, BlockId)> = (0..n)
            .flat_map(|i| {
                let bb = BlockId(i as u32);
                self.blocks[i].term.successors().map(move |succ| (succ, bb))
            })
            .collect();
        for (succ, bb) in edges {
            let t = succ.0 as usize;
            if !self.blocks[t].preds.contains(&bb) {
                self.blocks[t].preds.push(bb);
            }
        }
    }

    /// Computes reverse postorder (RPO) of reachable blocks starting from `BlockId(0)`.
    pub fn rpo(&self) -> Vec<BlockId> {
        let n = self.blocks.len();
        if n == 0 {
            return Vec::new();
        }
        let mut visited = vec![false; n];
        let mut post = Vec::with_capacity(n);
        fn dfs(f: &SemFunc, bb: BlockId, visited: &mut [bool], post: &mut Vec<BlockId>) {
            let idx = bb.0 as usize;
            if visited[idx] {
                return;
            }
            visited[idx] = true;
            match &f.blocks[idx].term {
                SemTerminator::Jump {
                    target,
                    ..
                } => dfs(f, *target, visited, post),
                SemTerminator::Branch {
                    then_bb,
                    else_bb,
                    ..
                } => {
                    dfs(f, *else_bb, visited, post);
                    dfs(f, *then_bb, visited, post);
                }
                SemTerminator::Return {
                    ..
                }
                | SemTerminator::Unreachable => {}
            }
            post.push(bb);
        }
        dfs(self, BlockId(0), &mut visited, &mut post);
        post.reverse();
        post
    }
}
