//! Safe ergonomic Rust host callback API (`HostCall` & `HostRegistry`) over `OP_CALL_HOST`.

use std::{
    cell::Cell,
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
};

use crate::{
    arc::{ArcHeap, LunaStr},
    context::{HostFn, STATUS_OK, STATUS_TRAP_OOB, STATUS_TRAP_OOM, VmContext},
    vm::{host_read_reg, host_write_reg},
};

/// Safe typed view of a host function invocation (`OP_CALL_HOST`).
pub struct HostCall<'a> {
    ctx: *mut VmContext,
    base_offset: u32,
    _marker: std::marker::PhantomData<&'a mut VmContext>,
}

impl<'a> HostCall<'a> {
    /// Reads argument slot `idx` as `i64`.
    pub fn arg_i64(&self, idx: u32) -> Result<i64, u32> {
        let slot = self.base_offset.checked_add(idx).ok_or(STATUS_TRAP_OOB)?;
        // SAFETY: `self.ctx` is valid for the duration of the host call.
        Ok(unsafe { host_read_reg(self.ctx, slot)? as i64 })
    }

    /// Reads argument slot `idx` as `u64`.
    pub fn arg_u64(&self, idx: u32) -> Result<u64, u32> {
        let slot = self.base_offset.checked_add(idx).ok_or(STATUS_TRAP_OOB)?;
        // SAFETY: `self.ctx` is valid for the duration of the host call.
        unsafe { host_read_reg(self.ctx, slot) }
    }

    /// Reads argument slot `idx` as `bool`.
    pub fn arg_bool(&self, idx: u32) -> Result<bool, u32> {
        Ok(self.arg_u64(idx)? != 0)
    }

    /// Reads argument slot `idx` as `f64`.
    pub fn arg_f64(&self, idx: u32) -> Result<f64, u32> {
        let slot = self.base_offset.checked_add(idx).ok_or(STATUS_TRAP_OOB)?;
        // SAFETY: `self.ctx` is valid for the duration of the host call.
        Ok(f64::from_bits(unsafe { host_read_reg(self.ctx, slot)? }))
    }

    /// Reads a 2-slot `LunaStr` starting at argument slot `idx` as `&str`.
    pub fn arg_str(&self, idx: u32) -> Result<String, u32> {
        let s0 = self.base_offset.checked_add(idx).ok_or(STATUS_TRAP_OOB)?;
        let s1 = s0.checked_add(1).ok_or(STATUS_TRAP_OOB)?;
        // SAFETY: `self.ctx` is valid for the duration of the host call.
        let (w0, w1) = unsafe { (host_read_reg(self.ctx, s0)?, host_read_reg(self.ctx, s1)?) };
        let lstr = LunaStr::from_slots(&[w0, w1]);
        // SAFETY: `ctx.arc_heap` is valid for the duration of the host call.
        let heap = unsafe {
            self.ctx
                .as_ref()
                .and_then(|c| c.arc_heap.cast::<ArcHeap>().as_ref())
                .ok_or(STATUS_TRAP_OOB)?
        };
        lstr.as_str(heap).map(str::to_owned).ok_or(STATUS_TRAP_OOB)
    }

    /// Writes an `i64` return value into slot 0 of the host call window.
    pub fn ret_i64(&mut self, value: i64) -> Result<(), u32> {
        // SAFETY: `self.ctx` is valid for the duration of the host call.
        unsafe { host_write_reg(self.ctx, self.base_offset, value as u64) }
    }

    /// Writes a `u64` return value into slot 0 of the host call window.
    pub fn ret_u64(&mut self, value: u64) -> Result<(), u32> {
        // SAFETY: `self.ctx` is valid for the duration of the host call.
        unsafe { host_write_reg(self.ctx, self.base_offset, value) }
    }

    /// Writes a `bool` return value into slot 0 of the host call window.
    pub fn ret_bool(&mut self, value: bool) -> Result<(), u32> {
        self.ret_u64(u64::from(value))
    }

    /// Writes an `f64` return value into slot 0 of the host call window.
    pub fn ret_f64(&mut self, value: f64) -> Result<(), u32> {
        // SAFETY: `self.ctx` is valid for the duration of the host call.
        unsafe { host_write_reg(self.ctx, self.base_offset, value.to_bits()) }
    }

    /// Allocates (if `> 14` bytes) and writes a 2-slot `LunaStr` return value into slots 0..2.
    pub fn ret_str(&mut self, value: &str) -> Result<(), u32> {
        // SAFETY: `self.ctx` and `arc_heap` are valid for the duration of the host call.
        let heap = unsafe {
            self.ctx
                .as_mut()
                .and_then(|c| c.arc_heap.cast::<ArcHeap>().as_mut())
                .ok_or(STATUS_TRAP_OOB)?
        };
        let lstr = LunaStr::try_from_str(value, heap).ok_or(STATUS_TRAP_OOM)?;
        let slots = lstr.slots();
        let s1 = self.base_offset.checked_add(1).ok_or(STATUS_TRAP_OOB)?;
        // SAFETY: `self.ctx` is valid for the duration of the host call.
        unsafe {
            host_write_reg(self.ctx, self.base_offset, slots[0])?;
            host_write_reg(self.ctx, s1, slots[1])
        }
    }
}

/// Thread-safe Rust host callback closure.
pub type HostClosure = Arc<dyn Fn(&mut HostCall<'_>) -> Result<(), u32> + Send + Sync>;

/// Registered host function entry (either raw C ABI or safe Rust closure).
#[derive(Clone)]
pub enum HostEntry {
    Raw(HostFn),
    Closure(HostClosure),
}

/// Named registry of host functions shared across [`crate::Vm`] instances and `HotReloadRuntime`.
#[derive(Clone, Default)]
pub struct HostRegistry {
    entries: HashMap<String, HostEntry>,
}

impl HostRegistry {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    /// Registers a safe Rust host closure under `name`.
    pub fn register<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: Fn(&mut HostCall<'_>) -> Result<(), u32> + Send + Sync + 'static,
    {
        self.entries.insert(name.into(), HostEntry::Closure(Arc::new(f)));
    }

    /// Registers a raw `extern "C"` [`HostFn`] under `name`.
    pub fn register_raw(&mut self, name: impl Into<String>, func: HostFn) {
        self.entries.insert(name.into(), HostEntry::Raw(func));
    }

    pub fn get(&self, name: &str) -> Option<&HostEntry> {
        self.entries.get(name)
    }
}

thread_local! {
    static ACTIVE_CLOSURES: Cell<*const [Option<HostClosure>]> = const { Cell::new(std::ptr::slice_from_raw_parts(std::ptr::null(), 0)) };
}

pub(crate) struct ActiveClosuresGuard {
    prev: *const [Option<HostClosure>],
}

impl ActiveClosuresGuard {
    pub(crate) fn enter(closures: &[Option<HostClosure>]) -> Self {
        let ptr: *const [Option<HostClosure>] = closures;
        let prev = ACTIVE_CLOSURES.with(|c| c.replace(ptr));
        Self {
            prev,
        }
    }
}

impl Drop for ActiveClosuresGuard {
    fn drop(&mut self) {
        ACTIVE_CLOSURES.with(|c| c.set(self.prev));
    }
}

/// Single `extern "C"` trampoline for all registered Rust [`HostClosure`]s.
/// Catches any Rust panic and converts it into `STATUS_TRAP_OOB` (zero unwind across C ABI).
pub(crate) unsafe extern "C" fn lunaria_host_closure_trampoline(
    ctx: *mut VmContext,
    base_offset: u32,
) -> u32 {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `ctx` is valid for the duration of `OP_CALL_HOST`.
        let c = unsafe { ctx.as_ref() }.ok_or(STATUS_TRAP_OOB)?;
        if c.pc_idx == 0 || c.code_base.is_null() {
            return Err(STATUS_TRAP_OOB);
        }
        // `ctx->pc_idx` points to the instruction immediately after `OP_CALL_HOST`.
        // SAFETY: `c.pc_idx - 1 < c.code_len` because `OP_CALL_HOST` just executed.
        let insn = unsafe { *c.code_base.add((c.pc_idx - 1) as usize) };
        let fn_id = ((insn >> 16) & 0xFFFF) as usize;
        let closure = ACTIVE_CLOSURES.with(|cell| {
            let slice_ptr = cell.get();
            if slice_ptr.is_null() {
                return None;
            }
            // SAFETY: `ActiveClosuresGuard` keeps the backing slice alive across `lunaria_vm_run`.
            unsafe { (&*slice_ptr).get(fn_id)?.clone() }
        });
        let f = closure.ok_or(STATUS_TRAP_OOB)?;
        let mut call = HostCall {
            ctx,
            base_offset,
            _marker: std::marker::PhantomData,
        };
        f(&mut call)
    }));
    match result {
        Ok(Ok(())) => STATUS_OK,
        Ok(Err(code)) => code,
        Err(_) => STATUS_TRAP_OOB,
    }
}
