//! Minimal function-level flat SSA IR (`Vec`-backed, freed per function).
//!
//! Pipeline:
//! 1. `lower`: AST + `CheckedProgram` -> `IrFunc` (Braun-style SSA with block params)
//! 2. `opt`:
//!    - Pass 1: SROA + in-place array-element forwarding
//!    - Pass 2: Array Header LICM (`ArrHdr` hoisted to loop preheader)
//!    - Pass 3: Redundant Bounds-Check Hoisting/Elimination (dominated, IV, bitmask)
//!    - Pass 4: Compile-Time ARC Elision (borrow-by-default `Retain`/`Release`)
//! 3. `regalloc`: Linear-scan register allocation over RPO live intervals (`0..255`)
//! 4. `emit`: Lowering to 32-bit fixed-width Lunaria bytecode

pub mod emit;
pub mod lower;
pub mod module;
pub mod opt;
pub mod regalloc;

pub use module::{generate_module, generate_module_spanned};

use lunaria_syntax::{BinOp, Span};

use crate::checker::FnId;
use crate::types::{ModuleId, TypeDefId};

/// Error produced during SSA IR lowering, register allocation, or bytecode emission,
/// carrying the offending module and source span when available.
#[derive(Clone, Debug)]
pub struct LowerError {
    pub module: Option<ModuleId>,
    pub span: Option<Span>,
    pub message: String,
}

impl LowerError {
    /// Creates an error anchored to a specific module and source span.
    pub fn at(module: ModuleId, span: Span, message: impl Into<String>) -> Self {
        Self {
            module: Some(module),
            span: Some(span),
            message: message.into(),
        }
    }
}

impl From<String> for LowerError {
    fn from(message: String) -> Self {
        Self {
            module: None,
            span: None,
            message,
        }
    }
}

impl From<&str> for LowerError {
    fn from(message: &str) -> Self {
        Self::from(message.to_owned())
    }
}

/// SSA value identifier (index into `IrFunc::val_types` / `val_defs`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Ord, PartialOrd)]
pub struct ValId(pub u32);

/// Basic block identifier (index into `IrFunc::blocks`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Ord, PartialOrd)]
pub struct BlockId(pub u32);

/// Instruction identifier (index into `IrFunc::insts`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Ord, PartialOrd)]
pub struct InstId(pub u32);

/// Sentinel for values defined by function/block parameters rather than an instruction.
pub const DEF_PARAM: InstId = InstId(u32::MAX);

/// Compact IR type classification.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum IrType {
    Unit,
    Bool,
    I64,
    U64,
    F64,
    /// Internal compiler-only place/data pointer (never exposed to user syntax).
    Ptr,
    /// ARC-managed heap handle (`[..]T`, `ref struct`, `map`).
    ArcHandle,
    /// Low/high slots of a 2-slot `str` value (`[ptr_or_inline, tag_len]`).
    StrLo,
    StrHi,
    /// FrameArena POD pointer (`arena struct`).
    ArenaPtr,
    /// Multi-slot value struct (before SROA).
    Struct {
        def: TypeDefId,
        slots: u8,
    },
}

impl IrType {
    pub const fn is_arc(self) -> bool {
        matches!(self, Self::ArcHandle)
    }

    pub const fn slots(self) -> u8 {
        match self {
            Self::Unit => 0,
            Self::Struct {
                slots,
                ..
            } => slots,
            _ => 1,
        }
    }
}

/// Comparison operator for `InstOp::Cmp` and fused branches.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum CmpOp {
    Eq,
    Ne,
    LtI64,
    LeI64,
    GtI64,
    GeI64,
    LtU64,
    LeU64,
    EqF64,
    NeF64,
    LtF64,
    LeF64,
}

impl CmpOp {
    pub const fn invert(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::LtI64 => Self::GeI64,
            Self::LeI64 => Self::GtI64,
            Self::GtI64 => Self::LeI64,
            Self::GeI64 => Self::LtI64,
            Self::LtU64 => Self::LeU64, // approximate; only used when exact
            Self::LeU64 => Self::LtU64,
            Self::EqF64 => Self::NeF64,
            Self::NeF64 => Self::EqF64,
            Self::LtF64 => Self::LeF64,
            Self::LeF64 => Self::LtF64,
        }
    }
}

/// Flat SSA instruction operation.
#[derive(Clone, Debug)]
pub enum InstOp {
    ConstI64(i64),
    ConstF64(u64),
    ConstBool(bool),
    Copy(ValId),

    BinOp {
        op: BinOp,
        lhs: ValId,
        rhs: ValId,
        is_float: bool,
        is_unsigned: bool,
    },
    AddI64Imm {
        lhs: ValId,
        imm: i8,
    },
    Neg {
        val: ValId,
        is_float: bool,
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

    // --- Value structs (eliminated by Pass 1 SROA when non-escaping) ---
    StructInit {
        def: TypeDefId,
        fields: Vec<ValId>,
    },
    FieldGet {
        base: ValId,
        slot_off: u8,
    },
    FieldSet {
        base: ValId,
        slot_off: u8,
        val: ValId,
    },

    // --- Arrays, Slices, Maps, Strings & Internal Place Pointers ---
    ArrayNew {
        elem_slots: u8,
        arc_mask: u64,
        str_mask: u64,
    },
    ArrayPush {
        arr: ValId,
        vals: Vec<ValId>,
    },
    ArrayLen {
        arr: ValId,
        slice_meta: Option<ValId>,
    },
    ArrayLoad {
        arr: ValId,
        slice_meta: Option<ValId>,
        idx: ValId,
        offset: u8,
        extra_dsts: Vec<ValId>,
    },
    ArrayStore {
        arr: ValId,
        slice_meta: Option<ValId>,
        idx: ValId,
        offset: u8,
        vals: Vec<ValId>,
    },
    ArraySlice {
        arr: ValId,
        slice_meta: Option<ValId>,
        lo: Option<ValId>,
        hi: Option<ValId>,
        flags: u8,
        out_meta: ValId,
    },
    MapNew {
        val_slots: u8,
        key_kind: u8,
    },
    MapInsert {
        map: ValId,
        key: ValId,
        val: ValId,
    },
    MapGet {
        map: ValId,
        key: ValId,
        found_val: ValId,
    },
    MapFind {
        map: ValId,
        key_vals: Vec<ValId>,
        is_str: bool,
    },
    LoadStr {
        text: String,
        len_val: ValId,
    },
    CmpEqStr {
        lhs: [ValId; 2],
        rhs: [ValId; 2],
    },
    StrRetain([ValId; 2]),
    StrRelease([ValId; 2]),
    StrLen {
        src: [ValId; 2],
    },
    StrConcat {
        lhs: [ValId; 2],
        rhs: [ValId; 2],
        hi_val: ValId,
    },
    StrSlice {
        src: [ValId; 2],
        start: ValId,
        end: ValId,
        hi_val: ValId,
    },
    FmtNew,
    FmtPush {
        buf: ValId,
        val: ValId,
        val_hi: Option<ValId>,
        kind: u8,
        spec_packed: u32,
    },
    FmtFinish {
        buf: ValId,
        hi_val: ValId,
    },
    CtxPush(ValId),
    CtxPop,
    /// Extracts `(data_ptr, len)` from an array header (0 FFI).
    /// Produces `data_ptr` as `inst.result`, and writes `len` to `len_val`.
    ArrHdr {
        arr: ValId,
        len_val: ValId,
    },
    /// Traps OOB if `(u64)idx >= (u64)len`.
    BoundsCheck {
        idx: ValId,
        len: ValId,
    },
    /// Checked 1-slot scalar array load (`i64`/`f64`).
    ArrGet1 {
        arr: ValId,
        idx: ValId,
    },
    /// Checked 1-slot scalar array store (`i64`/`f64`).
    ArrSet1 {
        arr: ValId,
        idx: ValId,
        val: ValId,
    },
    /// Unchecked 1-slot scalar array load using hoisted `data_ptr`.
    ArrGet1Raw {
        data_ptr: ValId,
        idx: ValId,
    },
    /// Unchecked 1-slot scalar array store using hoisted `data_ptr`.
    ArrSet1Raw {
        data_ptr: ValId,
        idx: ValId,
        val: ValId,
    },
    /// Checked element address: `ptr = hdr->data + idx * stride_slots * 8`.
    ElemAddr {
        arr: ValId,
        idx: ValId,
        stride_slots: u8,
    },
    /// Unchecked element address using hoisted `data_ptr`.
    ElemAddrRaw {
        data_ptr: ValId,
        idx: ValId,
        stride_slots: u8,
    },
    /// In-place field load from a `Ptr` (`((u64*)ptr)[slot_off]`).
    LoadOff {
        ptr: ValId,
        slot_off: u8,
    },
    /// In-place field store to a `Ptr` (`((u64*)ptr)[slot_off] = val`).
    StoreOff {
        ptr: ValId,
        slot_off: u8,
        val: ValId,
    },
    /// In-place multi-slot copy (`memcpy(dst_ptr, src_ptr, n_slots * 8)`).
    CopySlots {
        dst_ptr: ValId,
        src_ptr: ValId,
        n_slots: u8,
    },

    // --- Arena & Ref Structs ---
    ArenaAlloc {
        size_bytes: u16,
        align_shift: u8,
    },
    LoadArenaField {
        ptr: ValId,
        slot_off: u8,
    },
    StoreArenaField {
        ptr: ValId,
        slot_off: u8,
        val: ValId,
    },
    ArcAlloc {
        size_bytes: u16,
        arc_mask: u64,
        str_mask: u64,
    },
    LoadField {
        obj: ValId,
        slot_off: u8,
    },
    StoreField {
        obj: ValId,
        slot_off: u8,
        val: ValId,
    },

    // --- Calls ---
    Call {
        callee: FnId,
        args: Vec<ValId>,
        extra_rets: Vec<ValId>,
        ret_arc_mask: u64,
        ret_str_mask: u64,
    },
    CallHost {
        name: String,
        args: Vec<ValId>,
        extra_ret: Option<ValId>,
    },

    // --- Borrow-by-Default ARC (inserted by Pass 4) ---
    Retain(ValId),
    Release(ValId),

    /// Dead/eliminated instruction placeholder (skipped during regalloc & emit).
    Nop,
}

/// A single SSA instruction.
#[derive(Clone, Debug)]
pub struct Inst {
    pub result: Option<ValId>,
    pub op: InstOp,
}

/// Block terminator.
#[derive(Clone, Debug)]
pub enum Terminator {
    /// Unconditional jump with block-parameter arguments.
    Jump {
        target: BlockId,
        args: Vec<ValId>,
    },
    /// Conditional branch on `cond` (nonzero -> `then_bb`, zero -> `else_bb`).
    Branch {
        cond: ValId,
        then_bb: BlockId,
        then_args: Vec<ValId>,
        else_bb: BlockId,
        else_args: Vec<ValId>,
    },
    /// Fused compare-and-branch (`lhs <op> rhs` -> `then_bb`, else `else_bb`).
    BranchCmp {
        op: CmpOp,
        lhs: ValId,
        rhs: ValId,
        then_bb: BlockId,
        then_args: Vec<ValId>,
        else_bb: BlockId,
        else_args: Vec<ValId>,
    },
    /// Return from function (scalar or multi-slot).
    Return {
        vals: Vec<ValId>,
    },
    /// Unreachable / placeholder during construction.
    Unreachable,
}

/// A basic block in the flat SSA IR.
#[derive(Clone, Debug)]
pub struct BasicBlock {
    pub params: Vec<ValId>,
    pub insts: Vec<InstId>,
    pub term: Terminator,
    pub preds: Vec<BlockId>,
}

/// Function-level flat SSA IR (`Vec`-backed, dropped after bytecode emission).
#[derive(Clone, Debug)]
pub struct IrFunc {
    pub fn_id: FnId,
    pub name: String,
    /// `(ValId, IrType, owned)` — params are borrowed (`owned = false`) by default.
    pub params: Vec<(ValId, IrType, bool)>,
    pub ret_ty: IrType,
    pub blocks: Vec<BasicBlock>,
    pub insts: Vec<Inst>,
    pub inst_locs: Vec<Option<(u32, u32)>>,
    pub cur_loc: Option<(u32, u32)>,
    pub val_types: Vec<IrType>,
    pub val_defs: Vec<InstId>,
}

impl IrFunc {
    pub fn new(fn_id: FnId, name: String, ret_ty: IrType) -> Self {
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
        self.blocks.push(BasicBlock {
            params: Vec::new(),
            insts: Vec::new(),
            term: Terminator::Unreachable,
            preds: Vec::new(),
        });
        id
    }

    pub fn new_val(&mut self, ty: IrType, def: InstId) -> ValId {
        let id = ValId(self.val_types.len() as u32);
        self.val_types.push(ty);
        self.val_defs.push(def);
        id
    }

    pub fn add_block_param(&mut self, bb: BlockId, ty: IrType) -> ValId {
        let v = self.new_val(ty, DEF_PARAM);
        self.blocks[bb.0 as usize].params.push(v);
        v
    }

    pub fn push_inst(
        &mut self,
        bb: BlockId,
        ty: Option<IrType>,
        op: InstOp,
    ) -> (InstId, Option<ValId>) {
        let iid = InstId(self.insts.len() as u32);
        let result = ty.map(|t| self.new_val(t, iid));
        self.insts.push(Inst {
            result,
            op,
        });
        self.inst_locs.push(self.cur_loc);
        self.blocks[bb.0 as usize].insts.push(iid);
        (iid, result)
    }

    pub fn set_term(&mut self, bb: BlockId, term: Terminator) {
        self.blocks[bb.0 as usize].term = term;
    }

    /// Recomputes `preds` for all blocks from terminators.
    pub fn recompute_preds(&mut self) {
        for b in &mut self.blocks {
            b.preds.clear();
        }
        let n = self.blocks.len();
        for i in 0..n {
            let bb = BlockId(i as u32);
            match &self.blocks[i].term {
                Terminator::Jump {
                    target,
                    ..
                } => {
                    let t = target.0 as usize;
                    if !self.blocks[t].preds.contains(&bb) {
                        self.blocks[t].preds.push(bb);
                    }
                }
                Terminator::Branch {
                    then_bb,
                    else_bb,
                    ..
                }
                | Terminator::BranchCmp {
                    then_bb,
                    else_bb,
                    ..
                } => {
                    let t1 = then_bb.0 as usize;
                    let t2 = else_bb.0 as usize;
                    if !self.blocks[t1].preds.contains(&bb) {
                        self.blocks[t1].preds.push(bb);
                    }
                    if !self.blocks[t2].preds.contains(&bb) {
                        self.blocks[t2].preds.push(bb);
                    }
                }
                Terminator::Return {
                    ..
                }
                | Terminator::Unreachable => {}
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
        fn dfs(f: &IrFunc, bb: BlockId, visited: &mut [bool], post: &mut Vec<BlockId>) {
            let idx = bb.0 as usize;
            if visited[idx] {
                return;
            }
            visited[idx] = true;
            match &f.blocks[idx].term {
                Terminator::Jump {
                    target,
                    ..
                } => dfs(f, *target, visited, post),
                Terminator::Branch {
                    then_bb,
                    else_bb,
                    ..
                }
                | Terminator::BranchCmp {
                    then_bb,
                    else_bb,
                    ..
                } => {
                    dfs(f, *else_bb, visited, post);
                    dfs(f, *then_bb, visited, post);
                }
                Terminator::Return {
                    ..
                }
                | Terminator::Unreachable => {}
            }
            post.push(bb);
        }
        dfs(self, BlockId(0), &mut visited, &mut post);
        post.reverse();
        post
    }
}

macro_rules! visit_inst_uses {
    ($op:expr, $f:expr) => {
        match $op {
            InstOp::ConstI64(_)
            | InstOp::ConstF64(_)
            | InstOp::ConstBool(_)
            | InstOp::ArrayNew {
                ..
            }
            | InstOp::MapNew {
                ..
            }
            | InstOp::LoadStr {
                ..
            }
            | InstOp::CtxPop
            | InstOp::ArenaAlloc {
                ..
            }
            | InstOp::ArcAlloc {
                ..
            }
            | InstOp::Nop => {}
            InstOp::Copy(v)
            | InstOp::AddI64Imm {
                lhs: v,
                ..
            }
            | InstOp::Neg {
                val: v,
                ..
            }
            | InstOp::BitNot(v)
            | InstOp::Not(v)
            | InstOp::Cast {
                val: v,
                ..
            }
            | InstOp::FieldGet {
                base: v,
                ..
            }
            | InstOp::ArrHdr {
                arr: v,
                ..
            }
            | InstOp::LoadOff {
                ptr: v,
                ..
            }
            | InstOp::LoadArenaField {
                ptr: v,
                ..
            }
            | InstOp::LoadField {
                obj: v,
                ..
            }
            | InstOp::CtxPush(v)
            | InstOp::Retain(v)
            | InstOp::Release(v) => ($f)(v),
            InstOp::ArrayLen {
                arr,
                slice_meta,
            } => {
                ($f)(arr);
                if let Some(m) = slice_meta {
                    ($f)(m);
                }
            }
            InstOp::ArrayLoad {
                arr,
                slice_meta,
                idx,
                ..
            } => {
                ($f)(arr);
                if let Some(m) = slice_meta {
                    ($f)(m);
                }
                ($f)(idx);
            }
            InstOp::ArrayStore {
                arr,
                slice_meta,
                idx,
                vals,
                ..
            } => {
                ($f)(arr);
                if let Some(m) = slice_meta {
                    ($f)(m);
                }
                ($f)(idx);
                for v in vals {
                    ($f)(v);
                }
            }
            InstOp::ArraySlice {
                arr,
                slice_meta,
                lo,
                hi,
                ..
            } => {
                ($f)(arr);
                if let Some(m) = slice_meta {
                    ($f)(m);
                }
                if let Some(l) = lo {
                    ($f)(l);
                }
                if let Some(h) = hi {
                    ($f)(h);
                }
            }
            InstOp::MapInsert {
                map,
                key,
                val,
            } => {
                ($f)(map);
                ($f)(key);
                ($f)(val);
            }
            InstOp::MapGet {
                map,
                key,
                ..
            } => {
                ($f)(map);
                ($f)(key);
            }
            InstOp::MapFind {
                map,
                key_vals,
                ..
            } => {
                ($f)(map);
                for v in key_vals {
                    ($f)(v);
                }
            }
            InstOp::CmpEqStr {
                lhs,
                rhs,
            } => {
                for v in lhs {
                    ($f)(v);
                }
                for v in rhs {
                    ($f)(v);
                }
            }
            InstOp::BinOp {
                lhs,
                rhs,
                ..
            }
            | InstOp::Cmp {
                lhs,
                rhs,
                ..
            }
            | InstOp::BoundsCheck {
                idx: lhs,
                len: rhs,
            }
            | InstOp::ArrGet1 {
                arr: lhs,
                idx: rhs,
            }
            | InstOp::ArrGet1Raw {
                data_ptr: lhs,
                idx: rhs,
            }
            | InstOp::ElemAddr {
                arr: lhs,
                idx: rhs,
                ..
            }
            | InstOp::ElemAddrRaw {
                data_ptr: lhs,
                idx: rhs,
                ..
            }
            | InstOp::CopySlots {
                dst_ptr: lhs,
                src_ptr: rhs,
                ..
            }
            | InstOp::StoreOff {
                ptr: lhs,
                val: rhs,
                ..
            }
            | InstOp::StoreArenaField {
                ptr: lhs,
                val: rhs,
                ..
            }
            | InstOp::StoreField {
                obj: lhs,
                val: rhs,
                ..
            }
            | InstOp::FieldSet {
                base: lhs,
                val: rhs,
                ..
            } => {
                ($f)(lhs);
                ($f)(rhs);
            }
            InstOp::ArrSet1 {
                arr,
                idx,
                val,
            }
            | InstOp::ArrSet1Raw {
                data_ptr: arr,
                idx,
                val,
            } => {
                ($f)(arr);
                ($f)(idx);
                ($f)(val);
            }
            InstOp::StructInit {
                fields,
                ..
            }
            | InstOp::Call {
                args: fields,
                ..
            }
            | InstOp::CallHost {
                args: fields,
                ..
            } => {
                for v in fields {
                    ($f)(v);
                }
            }
            InstOp::ArrayPush {
                arr,
                vals,
            } => {
                ($f)(arr);
                for v in vals {
                    ($f)(v);
                }
            }
            InstOp::StrRetain(s)
            | InstOp::StrRelease(s)
            | InstOp::StrLen {
                src: s,
            } => {
                for v in s {
                    ($f)(v);
                }
            }
            InstOp::StrConcat {
                lhs,
                rhs,
                ..
            } => {
                for v in lhs {
                    ($f)(v);
                }
                for v in rhs {
                    ($f)(v);
                }
            }
            InstOp::StrSlice {
                src,
                start,
                end,
                ..
            } => {
                for v in src {
                    ($f)(v);
                }
                ($f)(start);
                ($f)(end);
            }
            InstOp::FmtNew => {}
            InstOp::FmtPush {
                buf,
                val,
                val_hi,
                ..
            } => {
                ($f)(buf);
                ($f)(val);
                if let Some(h) = val_hi {
                    ($f)(h);
                }
            }
            InstOp::FmtFinish {
                buf,
                ..
            } => {
                ($f)(buf);
            }
        }
    };
}

impl InstOp {
    /// Visits every `ValId` read by this instruction.
    pub fn for_each_use(&self, mut f: impl FnMut(ValId)) {
        visit_inst_uses!(self, |v: &ValId| f(*v));
    }

    /// Visits every `ValId` read by this instruction mutably.
    pub fn for_each_use_mut(&mut self, mut f: impl FnMut(&mut ValId)) {
        visit_inst_uses!(self, f);
    }
}

impl Terminator {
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
            Self::BranchCmp {
                lhs,
                rhs,
                then_args,
                else_args,
                ..
            } => {
                f(*lhs);
                f(*rhs);
                then_args.iter().copied().for_each(&mut f);
                else_args.iter().copied().for_each(f);
            }
            Self::Return {
                vals,
            } => vals.iter().copied().for_each(f),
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
            Self::BranchCmp {
                lhs,
                rhs,
                then_args,
                else_args,
                ..
            } => {
                f(lhs);
                f(rhs);
                then_args.iter_mut().for_each(&mut f);
                else_args.iter_mut().for_each(f);
            }
            Self::Return {
                vals,
            } => vals.iter_mut().for_each(f),
            Self::Unreachable => {}
        }
    }
}
