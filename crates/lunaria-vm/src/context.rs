//! `#[repr(C)]` VM context, call frame, status codes, and C99 kernel FFI bridge.

use std::{alloc::Layout, ffi::c_void, mem::offset_of};

use lunaria_handles::FrameArena;

use crate::arc::{ArcHeap, ArcObject};

pub const STATUS_OK: u32 = 0;
pub const STATUS_YIELDED: u32 = 1;
pub const STATUS_TRAP_FUEL: u32 = 2;
pub const STATUS_TRAP_OOB: u32 = 3;
pub const STATUS_TRAP_OOM: u32 = 4;

pub const MAX_CALL_DEPTH: usize = 256;

/// Typed execution status returned by the VM.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VmStatus {
    Ok = STATUS_OK,
    Yielded = STATUS_YIELDED,
    TrapFuel = STATUS_TRAP_FUEL,
    TrapOob = STATUS_TRAP_OOB,
    TrapOom = STATUS_TRAP_OOM,
}

impl VmStatus {
    pub const fn from_u32(raw: u32) -> Self {
        match raw {
            STATUS_OK => Self::Ok,
            STATUS_YIELDED => Self::Yielded,
            STATUS_TRAP_FUEL => Self::TrapFuel,
            STATUS_TRAP_OOM => Self::TrapOom,
            _ => Self::TrapOob,
        }
    }
}

/// Host callback signature invoked by `OP_CALL_HOST`.
pub type HostFn = unsafe extern "C" fn(ctx: *mut VmContext, base_offset: u32) -> u32;

/// Call frame storing only relative register-window offsets (never raw pointers).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallFrame {
    pub func_id: u32,
    pub base_offset: u32,
    pub saved_pc: u32,
    pub ret_reg: u8,
    pub _pad: [u8; 3],
}

/// Function table entry used by `OP_CALL`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FuncEntry {
    pub entry_pc: u32,
    pub max_stack_size: u32,
}

/// Shared `#[repr(C)]` VM execution state synchronized with `csrc/vm_context.h`.
#[repr(C)]
pub struct VmContext {
    pub code_base: *const u32,
    pub regs_base: *mut u64,
    pub consts_base: *const u64,
    pub frames_base: *mut CallFrame,
    pub host_fns: *const HostFn,
    pub func_table: *const FuncEntry,
    pub arc_heap: *mut c_void,
    pub frame_arena: *mut c_void,
    pub ctx_stack: *mut u64,
    pub yield_value: u64,
    pub code_len: u32,
    pub pc_idx: u32,
    pub regs_cap: u32,
    pub base_offset: u32,
    pub consts_len: u32,
    pub frames_cap: u32,
    pub frame_count: u32,
    pub fuel: i32,
    pub status: u32,
    pub yield_reg: u32,
    pub host_fns_len: u32,
    pub func_table_len: u32,
    pub ctx_cap: u32,
    pub ctx_len: u32,
}

const _: () = {
    assert!(std::mem::size_of::<CallFrame>() == 16);
    assert!(offset_of!(CallFrame, func_id) == 0);
    assert!(offset_of!(CallFrame, base_offset) == 4);
    assert!(offset_of!(CallFrame, saved_pc) == 8);
    assert!(offset_of!(CallFrame, ret_reg) == 12);

    assert!(std::mem::size_of::<FuncEntry>() == 8);
    assert!(offset_of!(FuncEntry, entry_pc) == 0);
    assert!(offset_of!(FuncEntry, max_stack_size) == 4);

    let ptr_size = std::mem::size_of::<*const u8>();
    assert!(offset_of!(VmContext, code_base) == 0);
    assert!(offset_of!(VmContext, yield_value) == 9 * ptr_size);
    assert!(offset_of!(VmContext, code_len) == 9 * ptr_size + 8);
    assert!(std::mem::size_of::<VmContext>() == 9 * ptr_size + 8 + 14 * 4);
};

unsafe extern "C" {
    /// Enters the C99 `musttail` (or Computed Goto / switch fallback) dispatch kernel.
    pub fn lunaria_vm_run(ctx: *mut VmContext) -> u32;
}

/// Allocates a zeroed ARC object of `size` bytes on `ctx->arc_heap`.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer with a non-null `arc_heap`, and `out_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_arc_alloc(
    ctx: *mut VmContext,
    size: u64,
    out_ptr: *mut u64,
) -> u32 {
    if ctx.is_null() || out_ptr.is_null() {
        return STATUS_TRAP_OOB;
    }
    // SAFETY: `ctx` was checked non-null and is owned by the active VM invocation.
    let heap_ptr = unsafe { (*ctx).arc_heap }.cast::<ArcHeap>();
    if heap_ptr.is_null() {
        return STATUS_TRAP_OOM;
    }
    let Ok(byte_len) = usize::try_from(size) else {
        return STATUS_TRAP_OOM;
    };
    // SAFETY: `heap_ptr` is non-null and uniquely accessed while the VM is running.
    let heap = unsafe { &mut *heap_ptr };
    let obj = heap.alloc_zeroed(byte_len);
    // SAFETY: `out_ptr` was checked non-null and points to a valid `u64` slot.
    unsafe {
        *out_ptr = obj as usize as u64;
    }
    STATUS_OK
}

/// Increments the non-atomic `u32` refcount of an ARC object.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_rc_inc(ctx: *mut VmContext, obj_ptr: u64) {
    if ctx.is_null() || obj_ptr == 0 {
        return;
    }
    // SAFETY: `ctx` was checked non-null and is owned by the active VM invocation.
    let heap_ptr = unsafe { (*ctx).arc_heap }.cast::<ArcHeap>();
    if heap_ptr.is_null() {
        return;
    }
    // SAFETY: `heap_ptr` is non-null and uniquely accessed while the VM is running.
    let heap = unsafe { &mut *heap_ptr };
    heap.rc_inc(obj_ptr as usize as *mut ArcObject);
}

/// Decrements the non-atomic `u32` refcount of an ARC object, freeing it if `rc == 0`.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_rc_dec(ctx: *mut VmContext, obj_ptr: u64) {
    if ctx.is_null() || obj_ptr == 0 {
        return;
    }
    // SAFETY: `ctx` was checked non-null and is owned by the active VM invocation.
    let heap_ptr = unsafe { (*ctx).arc_heap }.cast::<ArcHeap>();
    if heap_ptr.is_null() {
        return;
    }
    // SAFETY: `heap_ptr` is non-null and uniquely accessed while the VM is running.
    let heap = unsafe { &mut *heap_ptr };
    heap.rc_dec(obj_ptr as usize as *mut ArcObject);
}

/// Creates a `SlotMap` weak reference (`HandleKey`) for a live ARC object.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer and `out_key` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_weak_new(
    ctx: *mut VmContext,
    obj_ptr: u64,
    out_key: *mut u64,
) -> u32 {
    if ctx.is_null() || out_key.is_null() {
        return STATUS_TRAP_OOB;
    }
    // SAFETY: `ctx` was checked non-null and is owned by the active VM invocation.
    let heap_ptr = unsafe { (*ctx).arc_heap }.cast::<ArcHeap>();
    if heap_ptr.is_null() {
        return STATUS_TRAP_OOM;
    }
    // SAFETY: `heap_ptr` is non-null and uniquely accessed while the VM is running.
    let heap = unsafe { &mut *heap_ptr };
    let key_raw = heap.make_weak(obj_ptr as usize as *mut ArcObject).map_or(0, |k| k.raw());
    // SAFETY: `out_key` was checked non-null and points to a valid `u64` slot.
    unsafe {
        *out_key = key_raw;
    }
    STATUS_OK
}

/// Upgrades a `SlotMap` weak handle; returns the strong pointer (with `rc += 1`) or `0` if dead.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_weak_upgrade(ctx: *mut VmContext, raw_key: u64) -> u64 {
    if ctx.is_null() || raw_key == 0 {
        return 0;
    }
    // SAFETY: `ctx` was checked non-null and is owned by the active VM invocation.
    let heap_ptr = unsafe { (*ctx).arc_heap }.cast::<ArcHeap>();
    if heap_ptr.is_null() {
        return 0;
    }
    // SAFETY: `heap_ptr` is non-null and uniquely accessed while the VM is running.
    let heap = unsafe { &mut *heap_ptr };
    heap.upgrade_weak(raw_key).map_or(0, |p| p as usize as u64)
}

/// Allocates raw aligned bytes from `ctx->frame_arena`, returning `STATUS_TRAP_OOM` on exhaustion.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer and `out_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_arena_alloc(
    ctx: *mut VmContext,
    size: u64,
    align_shift: u64,
    out_ptr: *mut u64,
) -> u32 {
    if ctx.is_null() || out_ptr.is_null() {
        return STATUS_TRAP_OOB;
    }
    // SAFETY: `ctx` was checked non-null and is owned by the active VM invocation.
    let arena_ptr = unsafe { (*ctx).frame_arena }.cast::<FrameArena>();
    if arena_ptr.is_null() {
        return STATUS_TRAP_OOM;
    }
    let Ok(byte_len) = usize::try_from(size) else {
        return STATUS_TRAP_OOM;
    };
    let shift = u32::try_from(align_shift).unwrap_or(64);
    let Some(align) = 1_usize.checked_shl(shift) else {
        return STATUS_TRAP_OOB;
    };
    let Ok(layout) = Layout::from_size_align(byte_len, align) else {
        return STATUS_TRAP_OOB;
    };
    // SAFETY: `arena_ptr` is non-null and valid for the duration of the VM invocation.
    let arena = unsafe { &*arena_ptr };
    let Some(ptr) = arena.alloc_layout(layout) else {
        return STATUS_TRAP_OOM;
    };
    // SAFETY: `out_ptr` was checked non-null and points to a valid `u64` slot.
    unsafe {
        *out_ptr = ptr.as_ptr() as usize as u64;
    }
    STATUS_OK
}
