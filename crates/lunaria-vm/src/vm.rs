//! Safe high-level [`Vm`] wrapper owning registers, call frames, ARC heap, and frame arena.

use std::fmt;

use lunaria_handles::FrameArena;

use crate::{
    arc::ArcHeap,
    bytecode::{DebugInfo, Module},
    context::{
        CallFrame, FuncEntry, HostFn, MAX_CALL_DEPTH, STATUS_OK, STATUS_TRAP_OOB, VmContext,
        VmStatus, lunaria_vm_run,
    },
    host::{
        ActiveClosuresGuard, HostClosure, HostEntry, HostRegistry, lunaria_host_closure_trampoline,
    },
};

/// Default register stack capacity (4096 64-bit slots = 32 KiB).
pub const DEFAULT_REGS_CAP: usize = 4096;

/// Default context stack capacity (`CTX_PUSH` / `CTX_POP`).
pub const DEFAULT_CTX_CAP: usize = 256;

/// Default loop/call fuel budget for embedders (`lunac run` defaults to `u64::MAX`).
pub const DEFAULT_FUEL: u64 = 1_000_000;

/// Configuration for constructing a [`Vm`].
#[derive(Clone, Copy, Debug)]
pub struct VmConfig {
    pub regs_cap: usize,
    pub frames_cap: usize,
    pub ctx_cap: usize,
    pub arena_capacity: usize,
    pub arena_max_bytes: usize,
    pub max_heap_bytes: usize,
    pub initial_fuel: u64,
}

impl Default for VmConfig {
    fn default() -> Self {
        Self {
            regs_cap: DEFAULT_REGS_CAP,
            frames_cap: MAX_CALL_DEPTH,
            ctx_cap: DEFAULT_CTX_CAP,
            arena_capacity: 64 * 1024,
            arena_max_bytes: 64 * 1024 * 1024,
            max_heap_bytes: 64 * 1024 * 1024,
            initial_fuel: DEFAULT_FUEL,
        }
    }
}

/// A single frame in a runtime [`StackTrace`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackFrame {
    pub fn_id: Option<u32>,
    pub pc: u32,
    pub pc_offset_in_fn: u32,
    pub func_name: Option<String>,
    pub file: Option<String>,
    pub line: Option<u32>,
}

impl fmt::Display for StackFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.func_name, &self.file, self.line) {
            (Some(name), Some(file), Some(line)) => write!(f, "at {name} ({file}:{line})"),
            (Some(name), _, _) => write!(f, "at {name} (+0x{:04x})", self.pc_offset_in_fn),
            (None, Some(file), Some(line)) => {
                let fid = self.fn_id.unwrap_or(0);
                write!(f, "at fn#{fid} ({file}:{line})")
            }
            (None, _, _) => {
                if let Some(fid) = self.fn_id {
                    write!(f, "at fn#{fid} (+0x{:04x})", self.pc_offset_in_fn)
                } else {
                    write!(f, "at pc#0x{:04x}", self.pc)
                }
            }
        }
    }
}

/// Structured runtime stack trace captured on a VM trap (zero cost on normal execution).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackTrace {
    pub status: VmStatus,
    pub frames: Vec<StackFrame>,
}

impl fmt::Display for StackTrace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "runtime trap: {:?}", self.status)?;
        for (i, frame) in self.frames.iter().enumerate() {
            if i + 1 < self.frames.len() {
                writeln!(f, "  {frame}")?;
            } else {
                write!(f, "  {frame}")?;
            }
        }
        Ok(())
    }
}

/// High-level Lunaria virtual machine instance.
pub struct Vm {
    code: Vec<u32>,
    constants: Vec<u64>,
    func_table: Vec<FuncEntry>,
    debug: Option<DebugInfo>,
    regs: Vec<u64>,
    frames: Vec<CallFrame>,
    ctx_stack: Vec<u64>,
    host_fns: Vec<HostFn>,
    host_closures: Vec<Option<HostClosure>>,
    host_imports: Vec<String>,
    arc_heap: Box<ArcHeap>,
    frame_arena: Box<FrameArena>,
    pc_idx: u32,
    base_offset: u32,
    frame_count: u32,
    ctx_len: u32,
    fuel: u64,
    status: VmStatus,
    yield_value: u64,
    yield_reg: u32,
}

impl Vm {
    pub fn new(module: &Module) -> Self {
        Self::with_config(module, VmConfig::default())
    }

    pub fn with_config(module: &Module, config: VmConfig) -> Self {
        let mut code: Vec<u32> = Vec::with_capacity(module.code.len() + 1);
        code.extend(module.code.iter().map(|i| i.raw()));
        // Append sentinel invalid opcode (0xFF) so fallthrough traps STATUS_TRAP_OOB without per-op bounds check.
        code.push(0xFF);
        let func_table = module
            .functions
            .iter()
            .map(|f| FuncEntry {
                entry_pc: f.entry_pc,
                max_stack_size: u32::from(f.max_stack_size),
            })
            .collect();
        let frames_cap = config.frames_cap.min(MAX_CALL_DEPTH);

        let frame_arena =
            Box::new(FrameArena::chained(config.arena_capacity, config.arena_max_bytes));

        Self {
            code,
            constants: module.constants.clone(),
            func_table,
            debug: module.debug.clone(),
            regs: vec![0_u64; config.regs_cap],
            frames: vec![CallFrame::default(); frames_cap],
            ctx_stack: vec![0_u64; config.ctx_cap],
            host_fns: Vec::new(),
            host_closures: Vec::new(),
            host_imports: module.host_imports.clone(),
            arc_heap: Box::new(ArcHeap::with_max_bytes(config.max_heap_bytes)),
            frame_arena,
            pc_idx: 0,
            base_offset: 0,
            frame_count: 0,
            ctx_len: 0,
            fuel: config.initial_fuel,
            status: VmStatus::Ok,
            yield_value: 0,
            yield_reg: 0,
        }
    }

    /// Registers a host function and returns its 16-bit table index for `OP_CALL_HOST`.
    pub fn register_host_fn(&mut self, func: HostFn) -> u16 {
        let id = u16::try_from(self.host_fns.len()).expect("host function table full");
        self.host_fns.push(func);
        self.host_closures.push(None);
        id
    }

    /// Binds every import declared in `Module::host_imports` from `reg`.
    pub fn bind_hosts(&mut self, reg: &HostRegistry) -> Result<(), String> {
        self.host_fns.clear();
        self.host_closures.clear();
        for name in &self.host_imports {
            match reg.get(name) {
                Some(HostEntry::Raw(func)) => {
                    self.host_fns.push(*func);
                    self.host_closures.push(None);
                }
                Some(HostEntry::Closure(closure)) => {
                    self.host_fns.push(lunaria_host_closure_trampoline);
                    self.host_closures.push(Some(closure.clone()));
                }
                None => return Err(format!("unresolved host import: {name}")),
            }
        }
        Ok(())
    }

    /// Sets the remaining fuel budget.
    pub fn set_fuel(&mut self, fuel: u64) {
        self.fuel = fuel;
    }

    /// Returns the remaining fuel budget.
    pub fn fuel(&self) -> u64 {
        self.fuel
    }

    /// Returns the last VM execution status.
    pub fn status(&self) -> VmStatus {
        self.status
    }

    /// Captures a structured [`StackTrace`] from the current PC and active call frames.
    ///
    /// Only called on trap/error paths; normal VM execution never allocates or queries debug info.
    pub fn stack_trace(&self) -> StackTrace {
        let mut frames = Vec::with_capacity(self.frame_count as usize + 1);
        frames.push(self.frame_for_pc(self.pc_idx));
        let count = (self.frame_count as usize).min(self.frames.len());
        for cf in self.frames[..count].iter().rev() {
            frames.push(self.frame_for_pc(cf.saved_pc.saturating_sub(1)));
        }
        StackTrace {
            status: self.status,
            frames,
        }
    }

    fn frame_for_pc(&self, pc: u32) -> StackFrame {
        let mut best: Option<(u32, u32)> = None;
        for (idx, entry) in self.func_table.iter().enumerate() {
            if entry.entry_pc <= pc && best.is_none_or(|(_, prev_ep)| entry.entry_pc >= prev_ep) {
                best = Some((idx as u32, entry.entry_pc));
            }
        }
        let (fn_id, pc_offset_in_fn) = match best {
            Some((id, ep)) => (Some(id), pc.saturating_sub(ep)),
            None => (None, pc),
        };
        let (func_name, file, line) = if let Some(dbg) = &self.debug {
            let name = fn_id.and_then(|id| dbg.func_name(id as usize)).map(str::to_owned);
            let (file, line) = dbg
                .lookup_location(pc)
                .map_or((None, None), |(f, l)| (Some(f.to_owned()), Some(l)));
            (name, file, line)
        } else {
            (None, None, None)
        };
        StackFrame {
            fn_id,
            pc,
            pc_offset_in_fn,
            func_name,
            file,
            line,
        }
    }

    /// Returns the value yielded by the most recent `OP_YIELD`.
    pub fn yield_value(&self) -> u64 {
        self.yield_value
    }

    /// Reads register `idx` relative to the current frame's `base_offset`.
    pub fn reg(&self, idx: usize) -> Option<u64> {
        let slot = (self.base_offset as usize).checked_add(idx)?;
        self.regs.get(slot).copied()
    }

    /// Writes register `idx` relative to the current frame's `base_offset`.
    pub fn set_reg(&mut self, idx: usize, value: u64) -> bool {
        let Some(slot) = (self.base_offset as usize).checked_add(idx) else {
            return false;
        };
        if let Some(cell) = self.regs.get_mut(slot) {
            *cell = value;
            true
        } else {
            false
        }
    }

    pub fn arc_heap(&self) -> &ArcHeap {
        &self.arc_heap
    }

    /// Number of currently live ARC objects in this VM's heap.
    pub fn arc_live_count(&self) -> usize {
        self.arc_heap.live_count()
    }

    pub fn arc_heap_mut(&mut self) -> &mut ArcHeap {
        &mut self.arc_heap
    }

    pub fn frame_arena(&self) -> &FrameArena {
        &self.frame_arena
    }

    pub fn frame_arena_mut(&mut self) -> &mut FrameArena {
        &mut self.frame_arena
    }

    /// Resets VM execution state, clearing the ARC heap, frame arena, registers, and context stack.
    pub fn reset(&mut self) {
        self.clear_trap_state();
        self.pc_idx = 0;
        self.base_offset = 0;
        self.frame_count = 0;
        self.yield_value = 0;
        self.yield_reg = 0;
        self.status = VmStatus::Ok;
    }

    fn clear_trap_state(&mut self) {
        self.arc_heap.clear();
        self.frame_arena.reset();
        self.regs.fill(0);
        self.ctx_stack.fill(0);
        self.ctx_len = 0;
    }

    /// Starts execution at `entry_pc` (resetting call frames and register window).
    pub fn run(&mut self, entry_pc: u32) -> VmStatus {
        self.pc_idx = entry_pc;
        self.base_offset = 0;
        self.frame_count = 0;
        self.ctx_len = 0;
        self.status = VmStatus::Ok;
        self.exec_kernel()
    }

    /// Resumes a stackless coroutine suspended with [`VmStatus::Yielded`].
    ///
    /// If `resume_value` is `Some(v)`, writes `v` into the destination register specified by `OP_YIELD`.
    pub fn resume(&mut self, resume_value: Option<u64>) -> VmStatus {
        if self.status != VmStatus::Yielded {
            self.status = VmStatus::TrapOob;
            self.clear_trap_state();
            return self.status;
        }
        if let Some(val) = resume_value {
            let dst = self.yield_reg as usize;
            if !self.set_reg(dst, val) {
                self.status = VmStatus::TrapOob;
                self.clear_trap_state();
                return self.status;
            }
        }
        self.status = VmStatus::Ok;
        self.exec_kernel()
    }

    fn exec_kernel(&mut self) -> VmStatus {
        let mut ctx = VmContext {
            code_base: self.code.as_ptr(),
            regs_base: self.regs.as_mut_ptr(),
            consts_base: self.constants.as_ptr(),
            frames_base: self.frames.as_mut_ptr(),
            host_fns: self.host_fns.as_ptr(),
            func_table: self.func_table.as_ptr(),
            arc_heap: (&mut *self.arc_heap as *mut ArcHeap).cast(),
            frame_arena: (&mut *self.frame_arena as *mut FrameArena).cast(),
            ctx_stack: self.ctx_stack.as_mut_ptr(),
            yield_value: self.yield_value,
            code_len: (self.code.len().saturating_sub(1)) as u32,
            pc_idx: self.pc_idx,
            regs_cap: self.regs.len() as u32,
            base_offset: self.base_offset,
            consts_len: self.constants.len() as u32,
            frames_cap: self.frames.len() as u32,
            frame_count: self.frame_count,
            fuel: self.fuel,
            status: STATUS_OK,
            yield_reg: self.yield_reg,
            host_fns_len: self.host_fns.len() as u32,
            func_table_len: self.func_table.len() as u32,
            ctx_cap: self.ctx_stack.len() as u32,
            ctx_len: self.ctx_len,
            _pad: 0,
        };

        let _closures_guard = ActiveClosuresGuard::enter(&self.host_closures);
        // SAFETY: all pointers in `ctx` point to valid buffers owned by `self`
        // for the entire duration of `lunaria_vm_run`, and lengths match their capacities.
        let raw_status = unsafe { lunaria_vm_run(&mut ctx) };

        self.pc_idx = ctx.pc_idx;
        self.base_offset = ctx.base_offset;
        self.frame_count = ctx.frame_count;
        self.ctx_len = ctx.ctx_len;
        self.fuel = ctx.fuel;
        self.yield_value = ctx.yield_value;
        self.yield_reg = ctx.yield_reg;
        self.status = VmStatus::from_u32(raw_status);
        if !matches!(self.status, VmStatus::Ok | VmStatus::Yielded) {
            self.clear_trap_state();
        }
        self.status
    }
}

/// Resolves a register slot pointer at `abs_slot` after bounds validation.
///
/// # Safety
/// `ctx` must be null or a valid `VmContext` pointer passed into a [`HostFn`].
unsafe fn host_reg_slot(ctx: *const VmContext, abs_slot: u32) -> Result<*mut u64, u32> {
    // SAFETY: `ctx` is null or valid for the duration of the host call.
    let c = unsafe { ctx.as_ref() }.ok_or(STATUS_TRAP_OOB)?;
    if abs_slot >= c.regs_cap || c.regs_base.is_null() {
        return Err(STATUS_TRAP_OOB);
    }
    // SAFETY: `abs_slot < c.regs_cap` and `c.regs_base` is valid.
    Ok(unsafe { c.regs_base.add(abs_slot as usize) })
}

/// Helper for host functions to read a register at `abs_slot` safely.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer passed into a [`HostFn`].
pub unsafe fn host_read_reg(ctx: *const VmContext, abs_slot: u32) -> Result<u64, u32> {
    // SAFETY: `host_reg_slot` validates `ctx` and bounds before returning the slot pointer.
    Ok(unsafe { *host_reg_slot(ctx, abs_slot)? })
}

/// Helper for host functions to write a register at `abs_slot` safely.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer passed into a [`HostFn`].
pub unsafe fn host_write_reg(ctx: *mut VmContext, abs_slot: u32, value: u64) -> Result<(), u32> {
    // SAFETY: `host_reg_slot` validates `ctx` and bounds before returning the writable slot pointer.
    unsafe { *host_reg_slot(ctx, abs_slot)? = value };
    Ok(())
}
