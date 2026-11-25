//! `#[repr(C)]` VM context, call frame, status codes, and C99 kernel FFI bridge.

use std::{alloc::Layout, ffi::c_void, mem::offset_of};

use lunaria_handles::FrameArena;

use crate::arc::{ArcHeap, ArcObject, LunaStr, SSO_MAX_LEN};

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

/// Extracts `&mut ArcHeap` from a non-null `VmContext` pointer.
///
/// # Safety
/// `ctx` must be null or point to a valid `VmContext` whose `arc_heap` is uniquely accessible.
unsafe fn arc_heap_mut<'a>(ctx: *mut VmContext) -> Option<&'a mut ArcHeap> {
    // SAFETY: `ctx` is null or points to a valid active `VmContext`.
    let ctx_ref = unsafe { ctx.as_ref()? };
    // SAFETY: `arc_heap` is null or uniquely accessed while the VM is running.
    unsafe { ctx_ref.arc_heap.cast::<ArcHeap>().as_mut() }
}

/// Validates `ctx` and `out`, runs `f`, and writes the result into `*out`.
///
/// # Safety
/// `ctx` must be null or a valid `VmContext`, and `out` must be null or writable.
unsafe fn with_ctx_out(
    ctx: *mut VmContext,
    out: *mut u64,
    f: impl FnOnce(&mut VmContext) -> Result<u64, u32>,
) -> u32 {
    // SAFETY: caller guarantees `ctx` is null or valid, and `out` is null or writable.
    let (Some(c), Some(slot)) = (unsafe { ctx.as_mut() }, unsafe { out.as_mut() }) else {
        return STATUS_TRAP_OOB;
    };
    match f(c) {
        Ok(val) => {
            *slot = val;
            STATUS_OK
        }
        Err(code) => code,
    }
}

/// Runs `f` on a non-zero `obj_ptr` if `ctx` has a valid `ArcHeap`.
///
/// # Safety
/// `ctx` must be null or a valid `VmContext` pointer.
unsafe fn with_arc_obj(
    ctx: *mut VmContext,
    obj_ptr: u64,
    f: impl FnOnce(&mut ArcHeap, *mut ArcObject),
) {
    // SAFETY: `ctx` is null or a valid active `VmContext` pointer.
    if obj_ptr != 0
        && let Some(heap) = (unsafe { arc_heap_mut(ctx) })
    {
        f(heap, obj_ptr as usize as *mut ArcObject);
    }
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
    // SAFETY: caller upholds `ctx` and `out_ptr` validity.
    unsafe {
        with_ctx_out(ctx, out_ptr, |c| {
            // SAFETY: `c.arc_heap` is uniquely accessed while the VM is running.
            let heap = c.arc_heap.cast::<ArcHeap>().as_mut().ok_or(STATUS_TRAP_OOM)?;
            let byte_len = usize::try_from(size).map_err(|_| STATUS_TRAP_OOM)?;
            Ok(heap.alloc_zeroed(byte_len) as usize as u64)
        })
    }
}

#[repr(C)]
pub struct ArrayBuffer {
    slots: *mut u64,
    len: u32,
    width: u32,
}

/// Creates an ARC array with the given nonzero slot width.
///
/// # Safety
/// The dispatch kernel must provide a valid context and output slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_array_new(
    ctx: *mut VmContext,
    width: u8,
    out: *mut u64,
) -> u32 {
    if width == 0 {
        return STATUS_TRAP_OOB;
    }
    // SAFETY: the dispatch kernel supplies the active context and an in-bounds output register.
    unsafe {
        with_ctx_out(ctx, out, |c| {
            let heap = c.arc_heap.cast::<ArcHeap>().as_mut().ok_or(STATUS_TRAP_OOM)?;
            Ok(heap.alloc_array(width) as usize as u64)
        })
    }
}

/// Returns the current backing buffer for a live array. The pointer stays valid
/// until the next operation on this heap.
///
/// # Safety
/// The dispatch kernel must provide a valid context and output buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_array_buffer(
    ctx: *mut VmContext,
    obj: u64,
    out: *mut ArrayBuffer,
) -> u32 {
    // SAFETY: the dispatch kernel exclusively owns the heap.
    let Some(array) = (unsafe { arc_heap_mut(ctx) })
        .and_then(|heap| heap.array_mut(obj as usize as *const ArcObject))
    else {
        return STATUS_TRAP_OOB;
    };
    // SAFETY: out points to the dispatcher’s ArrayBuffer on the stack.
    unsafe {
        out.write(ArrayBuffer {
            slots: array.slots.as_mut_ptr(),
            len: (array.slots.len() / usize::from(array.width)) as u32,
            width: u32::from(array.width),
        })
    };
    STATUS_OK
}

/// Appends one element to a live array.
///
/// # Safety
/// The context must be valid and active. The input must reference initialized,
/// in-bounds registers that do not alias the array buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_array_push(
    ctx: *mut VmContext,
    obj: u64,
    slots: *const u64,
    width: u8,
) -> u32 {
    // SAFETY: the dispatch kernel exclusively owns the heap.
    let Some(array) = (unsafe { arc_heap_mut(ctx) })
        .and_then(|heap| heap.array_mut(obj as usize as *const ArcObject))
    else {
        return STATUS_TRAP_OOB;
    };
    if width != array.width {
        return STATUS_TRAP_OOB;
    }
    let width = usize::from(width);
    if array.slots.len() / width >= u32::MAX as usize || array.slots.try_reserve(width).is_err() {
        return STATUS_TRAP_OOM;
    }
    // SAFETY: the dispatch kernel validates the input range in its register file.
    array.slots.extend_from_slice(unsafe { std::slice::from_raw_parts(slots, width) });
    STATUS_OK
}

/// Loads a UTF-8 string packed in the constant pool into two registers.
///
/// # Safety
/// The active context must provide a valid constant buffer and two writable registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_load_str(
    ctx: *mut VmContext,
    constant: u16,
    dst: *mut [u64; 2],
) -> u32 {
    // SAFETY: the context and its constant table are valid for this call.
    let c = unsafe { &*ctx };
    // SAFETY: the VM provides a non-null table pointer, even for an empty table.
    let constants = unsafe { std::slice::from_raw_parts(c.consts_base, c.consts_len as usize) };
    let Some((&len, words)) = constants.get(usize::from(constant)..).and_then(<[_]>::split_first)
    else {
        return STATUS_TRAP_OOB;
    };
    let Ok(len) = usize::try_from(len) else {
        return STATUS_TRAP_OOB;
    };
    let Some(words) = words.get(..len.div_ceil(8)) else {
        return STATUS_TRAP_OOB;
    };
    let mut inline = [0; SSO_MAX_LEN];
    let mut heap_bytes = Vec::new();
    let bytes = if len <= inline.len() {
        &mut inline[..len]
    } else {
        if heap_bytes.try_reserve_exact(len).is_err() {
            return STATUS_TRAP_OOM;
        }
        heap_bytes.resize(len, 0);
        heap_bytes.as_mut_slice()
    };
    for (chunk, word) in bytes.chunks_mut(8).zip(words) {
        chunk.copy_from_slice(&word.to_le_bytes()[..chunk.len()]);
    }
    let Ok(str) = std::str::from_utf8(bytes) else {
        return STATUS_TRAP_OOB;
    };
    // SAFETY: the active VM context owns the heap exclusively during this allocation.
    let Some(heap) = (unsafe { arc_heap_mut(ctx) }) else {
        return STATUS_TRAP_OOM;
    };
    // SAFETY: the C handler validates that dst spans two writable registers.
    unsafe { dst.write(LunaStr::from_str(str, heap).slots()) };
    STATUS_OK
}

/// Compares strings by contents, accepting both inline and heap representations.
///
/// # Safety
/// The context and both two-slot operands must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_str_eq(
    ctx: *mut VmContext,
    lhs: *const [u64; 2],
    rhs: *const [u64; 2],
) -> u32 {
    // SAFETY: the context points to a live heap and comparison only reads it.
    let Some(heap) = (unsafe { (*ctx).arc_heap.cast::<ArcHeap>().as_ref() }) else {
        return 0;
    };
    // SAFETY: the caller checks that each operand spans two initialized slots.
    let (left, right) = unsafe { (LunaStr::from_slots(&*lhs), LunaStr::from_slots(&*rhs)) };
    u32::from(left.as_str(heap).zip(right.as_str(heap)).is_some_and(|(a, b)| a == b))
}

/// Resolves an eight-byte field of a live ARC object by slot offset.
///
/// # Safety
/// `ctx` must be a valid active VM context, or null. The pointer is valid until
/// the next heap operation and must only be used to access the selected slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_field(ctx: *mut VmContext, obj_ptr: u64, slot: u8) -> *mut u8 {
    let offset = usize::from(slot) * size_of::<u64>();
    // SAFETY: the dispatch kernel owns the heap for the duration of this call.
    unsafe { arc_heap_mut(ctx) }
        .and_then(|heap| heap.payload_mut(obj_ptr as usize as *const ArcObject))
        .and_then(|payload| payload.get_mut(offset..offset + size_of::<u64>()))
        .map_or(std::ptr::null_mut(), |field| field.as_mut_ptr())
}

/// Resolves an eight-byte slot within the active FrameArena region.
///
/// # Safety
/// `ctx` must be a valid active VM context with exclusive access to the arena.
/// The returned pointer is valid until the arena is reset or dropped.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_arena_field(
    ctx: *mut VmContext,
    obj_ptr: u64,
    slot: u8,
) -> *mut u8 {
    // SAFETY: the active VM context owns the arena and cannot reset it here.
    let Some(arena) = (unsafe { (*ctx).frame_arena.cast::<FrameArena>().as_mut() }) else {
        return std::ptr::null_mut();
    };
    let start = arena.used_ptr().cast_mut();
    let size = size_of::<u64>();
    let requested = usize::try_from(obj_ptr)
        .ok()
        .and_then(|addr| addr.checked_sub(start.addr()))
        .and_then(|off| off.checked_add(usize::from(slot) * size));
    match requested.zip(arena.used().checked_sub(size)) {
        Some((off, last)) if off <= last => start.wrapping_add(off),
        _ => std::ptr::null_mut(),
    }
}

/// Increments the non-atomic `u32` refcount of an ARC object.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_rc_inc(ctx: *mut VmContext, obj_ptr: u64) {
    // SAFETY: `ctx` is null or a valid active `VmContext` pointer.
    unsafe { with_arc_obj(ctx, obj_ptr, ArcHeap::rc_inc) };
}

/// Decrements the non-atomic `u32` refcount of an ARC object, freeing it if `rc == 0`.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_rc_dec(ctx: *mut VmContext, obj_ptr: u64) {
    // SAFETY: `ctx` is null or a valid active `VmContext` pointer.
    unsafe { with_arc_obj(ctx, obj_ptr, ArcHeap::rc_dec) };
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
    // SAFETY: caller upholds `ctx` and `out_key` validity.
    unsafe {
        with_ctx_out(ctx, out_key, |c| {
            // SAFETY: `c.arc_heap` is uniquely accessed while the VM is running.
            let heap = c.arc_heap.cast::<ArcHeap>().as_mut().ok_or(STATUS_TRAP_OOM)?;
            Ok(heap.make_weak(obj_ptr as usize as *mut ArcObject).map_or(0, |k| k.raw()))
        })
    }
}

/// Upgrades a `SlotMap` weak handle; returns the strong pointer (with `rc += 1`) or `0` if dead.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_weak_upgrade(ctx: *mut VmContext, raw_key: u64) -> u64 {
    if raw_key == 0 {
        return 0;
    }
    // SAFETY: `ctx` is null or a valid active `VmContext` pointer.
    let Some(heap) = (unsafe { arc_heap_mut(ctx) }) else {
        return 0;
    };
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
    // SAFETY: caller upholds `ctx` and `out_ptr` validity.
    unsafe {
        with_ctx_out(ctx, out_ptr, |c| {
            // SAFETY: `c.frame_arena` is valid for the duration of the VM invocation.
            let arena = c.frame_arena.cast::<FrameArena>().as_ref().ok_or(STATUS_TRAP_OOM)?;
            let byte_len = usize::try_from(size).map_err(|_| STATUS_TRAP_OOM)?;
            let align = u32::try_from(align_shift)
                .ok()
                .and_then(|s| 1_usize.checked_shl(s))
                .ok_or(STATUS_TRAP_OOB)?;
            let layout = Layout::from_size_align(byte_len, align).map_err(|_| STATUS_TRAP_OOB)?;
            let ptr = arena.alloc_layout(layout).ok_or(STATUS_TRAP_OOM)?;
            Ok(ptr.as_ptr() as usize as u64)
        })
    }
}
