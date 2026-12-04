//! `#[repr(C)]` VM context, call frame, status codes, and C99 kernel FFI bridge.

use std::{alloc::Layout, ffi::c_void, mem::offset_of};

use lunaria_handles::FrameArena;

use crate::arc::{
    ARC_KIND_ARRAY, ARC_KIND_MAP, ArcArray, ArcHeader, ArcHeap, ArcMap, ArcObject, DropDesc,
    LunaStr, SSO_MAX_LEN,
};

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
    pub fuel: u64,
    pub code_len: u32,
    pub pc_idx: u32,
    pub regs_cap: u32,
    pub base_offset: u32,
    pub consts_len: u32,
    pub frames_cap: u32,
    pub frame_count: u32,
    pub status: u32,
    pub yield_reg: u32,
    pub host_fns_len: u32,
    pub func_table_len: u32,
    pub ctx_cap: u32,
    pub ctx_len: u32,
    pub _pad: u32,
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
    assert!(offset_of!(VmContext, fuel) == 9 * ptr_size + 8);
    assert!(offset_of!(VmContext, code_len) == 9 * ptr_size + 16);
    assert!(std::mem::size_of::<VmContext>() == 9 * ptr_size + 16 + 14 * 4);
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

/// Allocates a zeroed ARC object of `size` bytes on `ctx->arc_heap`.
///
/// # Safety
/// `ctx` must be a valid `VmContext` pointer with a non-null `arc_heap`, and `out_ptr` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_arc_alloc(
    ctx: *mut VmContext,
    size: u64,
    arc_mask: u64,
    str_mask: u64,
    out_ptr: *mut u64,
) -> u32 {
    // SAFETY: caller upholds `ctx` and `out_ptr` validity.
    unsafe {
        with_ctx_out(ctx, out_ptr, |c| {
            // SAFETY: `c.arc_heap` is uniquely accessed while the VM is running.
            let heap = c.arc_heap.cast::<ArcHeap>().as_mut().ok_or(STATUS_TRAP_OOM)?;
            let byte_len = usize::try_from(size).map_err(|_| STATUS_TRAP_OOM)?;
            let ptr = heap.try_alloc_zeroed(byte_len).ok_or(STATUS_TRAP_OOM)?;
            if !heap.set_drop_desc(
                ptr,
                DropDesc {
                    arc_mask,
                    str_mask,
                },
            ) {
                heap.rc_dec(ptr);
                return Err(STATUS_TRAP_OOM);
            }
            Ok(ptr as usize as u64)
        })
    }
}

/// Cold drop helper called by C `OP_RELEASE` / `OP_RC_DEC` when `hdr->rc == 0`.
///
/// # Safety
/// `ctx` must be a valid `VmContext` with a live `arc_heap` and `hdr` must be a live `ArcHeader` with `rc == 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_arc_drop(ctx: *mut VmContext, hdr: *mut ArcHeader) {
    if hdr.is_null() {
        return;
    }
    // SAFETY: `ctx` is a valid active `VmContext` with exclusive `arc_heap` access.
    if let Some(heap) = unsafe { arc_heap_mut(ctx) } {
        unsafe { heap.drop_object(hdr) };
    }
}

/// Creates an ARC array with the given nonzero slot width.
///
/// # Safety
/// The dispatch kernel must provide a valid context and output slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_array_new(
    ctx: *mut VmContext,
    width: u8,
    arc_mask: u64,
    str_mask: u64,
    out: *mut u64,
) -> u32 {
    if width == 0 {
        return STATUS_TRAP_OOB;
    }
    // SAFETY: the dispatch kernel supplies the active context and an in-bounds output register.
    unsafe {
        with_ctx_out(ctx, out, |c| {
            let heap = c.arc_heap.cast::<ArcHeap>().as_mut().ok_or(STATUS_TRAP_OOM)?;
            let ptr = heap.try_alloc_array(width).ok_or(STATUS_TRAP_OOM)?;
            if !heap.set_drop_desc(
                ptr,
                DropDesc {
                    arc_mask,
                    str_mask,
                },
            ) {
                heap.rc_dec(ptr);
                return Err(STATUS_TRAP_OOM);
            }
            Ok(ptr as usize as u64)
        })
    }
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
    if obj == 0 {
        return STATUS_TRAP_OOB;
    }
    // SAFETY: the dispatch kernel exclusively owns the heap.
    let Some(heap) = (unsafe { arc_heap_mut(ctx) }) else {
        return STATUS_TRAP_OOB;
    };
    let hdr = obj as usize as *mut ArcHeader;
    // SAFETY: `hdr` is a live ARC object pointer.
    if unsafe { (*hdr).kind } != ARC_KIND_ARRAY {
        return STATUS_TRAP_OOB;
    }
    let arr = hdr.cast::<ArcArray>();
    // SAFETY: `arr` is a live `ArcArray` and `slots` has `width` valid u64s.
    match unsafe { heap.array_push(arr, slots, width) } {
        Ok(()) => STATUS_OK,
        Err(()) => STATUS_TRAP_OOM,
    }
}

/// Creates an empty O(1) open-addressing `ArcMap`.
///
/// # Safety
/// The dispatch kernel must provide a valid context and output slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_map_new(
    ctx: *mut VmContext,
    key_kind: u8,
    val_width: u8,
    out: *mut u64,
) -> u32 {
    // SAFETY: the dispatch kernel supplies the active context and an in-bounds output register.
    unsafe {
        with_ctx_out(ctx, out, |c| {
            let heap = c.arc_heap.cast::<ArcHeap>().as_mut().ok_or(STATUS_TRAP_OOM)?;
            let ptr = heap.try_alloc_map(key_kind, val_width).ok_or(STATUS_TRAP_OOM)?;
            Ok(ptr as usize as u64)
        })
    }
}

/// Inserts or updates a scalar `u64` key in a live `ArcMap` (cold path for growth/rehash).
///
/// # Safety
/// `ctx` must be valid, `obj` must point to a live `ArcMap`, and `val` must be valid for `val_width` u64s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_map_insert_u64(
    ctx: *mut VmContext,
    obj: u64,
    key: u64,
    val: *const u64,
) -> u32 {
    if obj == 0 {
        return STATUS_TRAP_OOB;
    }
    let Some(heap) = (unsafe { arc_heap_mut(ctx) }) else {
        return STATUS_TRAP_OOB;
    };
    let hdr = obj as usize as *mut ArcHeader;
    if unsafe { (*hdr).kind } != ARC_KIND_MAP {
        return STATUS_TRAP_OOB;
    }
    match unsafe { heap.map_insert_u64(hdr.cast::<ArcMap>(), key, val) } {
        Ok(()) => STATUS_OK,
        Err(()) => STATUS_TRAP_OOM,
    }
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
    // SAFETY: `ctx` is null or points to a valid active `VmContext`.
    let Some(c) = (unsafe { ctx.as_ref() }) else {
        return STATUS_TRAP_OOB;
    };
    if c.consts_len == 0 || c.consts_base.is_null() {
        return STATUS_TRAP_OOB;
    }
    // SAFETY: `consts_base` is non-null and valid for `consts_len` elements.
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
    let Some(out) = LunaStr::try_from_str(str, heap) else {
        return STATUS_TRAP_OOM;
    };
    // SAFETY: the C handler validates that dst spans two writable registers.
    unsafe { dst.write(out.slots()) };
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
    // SAFETY: `ctx` is null or points to a valid active `VmContext` with a live heap.
    let Some(heap) = (unsafe { ctx.as_ref().and_then(|c| c.arc_heap.cast::<ArcHeap>().as_ref()) })
    else {
        return 0;
    };
    // SAFETY: the caller checks that each operand spans two initialized slots.
    let (left, right) = unsafe { (LunaStr::from_slots(&*lhs), LunaStr::from_slots(&*rhs)) };
    u32::from(left.as_str(heap).zip(right.as_str(heap)).is_some_and(|(a, b)| a == b))
}

/// Concatenates two 2-slot `LunaStr` values into a new 2-slot `LunaStr`.
///
/// # Safety
/// `ctx`, `lhs`, `rhs`, and `dst` must be valid pointers for 2-slot registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_str_concat(
    ctx: *mut VmContext,
    lhs: *const [u64; 2],
    rhs: *const [u64; 2],
    dst: *mut [u64; 2],
) -> u32 {
    let Some(heap) = (unsafe { arc_heap_mut(ctx) }) else {
        return STATUS_TRAP_OOM;
    };
    let (left, right) = unsafe { (LunaStr::from_slots(&*lhs), LunaStr::from_slots(&*rhs)) };
    let (Some(a), Some(b)) = (left.as_str(heap), right.as_str(heap)) else {
        return STATUS_TRAP_OOB;
    };
    let Some(total_len) = a.len().checked_add(b.len()) else {
        return STATUS_TRAP_OOM;
    };
    let mut combined = String::new();
    if combined.try_reserve_exact(total_len).is_err() {
        return STATUS_TRAP_OOM;
    }
    combined.push_str(a);
    combined.push_str(b);
    let Some(out) = LunaStr::try_from_str(&combined, heap) else {
        return STATUS_TRAP_OOM;
    };
    unsafe { dst.write(out.slots()) };
    STATUS_OK
}

/// Slices a 2-slot `LunaStr` by byte range `[lo..hi)` with UTF-8 char-boundary validation.
///
/// # Safety
/// `ctx`, `src`, and `dst` must be valid pointers for 2-slot registers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_str_slice(
    ctx: *mut VmContext,
    src: *const [u64; 2],
    lo: u64,
    hi: u64,
    dst: *mut [u64; 2],
) -> u32 {
    let Some(heap) = (unsafe { arc_heap_mut(ctx) }) else {
        return STATUS_TRAP_OOM;
    };
    let s_val = unsafe { LunaStr::from_slots(&*src) };
    let Some(s) = s_val.as_str(heap) else {
        return STATUS_TRAP_OOB;
    };
    let (Ok(lo), Ok(hi)) = (usize::try_from(lo), usize::try_from(hi)) else {
        return STATUS_TRAP_OOB;
    };
    if lo > hi || hi > s.len() || !s.is_char_boundary(lo) || !s.is_char_boundary(hi) {
        return STATUS_TRAP_OOB;
    }
    let slice = s[lo..hi].to_owned();
    let Some(out) = LunaStr::try_from_str(&slice, heap) else {
        return STATUS_TRAP_OOM;
    };
    unsafe { dst.write(out.slots()) };
    STATUS_OK
}

/// Allocates a temporary `Vec<u8>` string builder tracked on `ctx->arc_heap`.
///
/// # Safety
/// `ctx` and `out_buf` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_fmt_new(ctx: *mut VmContext, out_buf: *mut u64) -> u32 {
    let (Some(heap), Some(slot)) = (unsafe { arc_heap_mut(ctx) }, unsafe { out_buf.as_mut() })
    else {
        return STATUS_TRAP_OOB;
    };
    *slot = heap.alloc_fmt_builder() as usize as u64;
    STATUS_OK
}

/// Appends one statically-typed formatted value to a `FmtNew` builder.
///
/// # Safety
/// `ctx` must be valid, `buf` must be a live builder from `lunaria_rt_fmt_new`, and `val` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_fmt_push(
    ctx: *mut VmContext,
    buf: u64,
    val: *const u64,
    kind: u8,
    spec_raw: u32,
) -> u32 {
    if buf == 0 || val.is_null() {
        return STATUS_TRAP_OOB;
    }
    let out = unsafe { &mut *(buf as usize as *mut Vec<u8>) };
    let spec = crate::fmt::FmtSpec::unpack(spec_raw);
    let res = match kind {
        crate::fmt::FMT_KIND_I64 => crate::fmt::fmt_i64(out, unsafe { *val } as i64, spec),
        crate::fmt::FMT_KIND_U64 => crate::fmt::fmt_u64(out, unsafe { *val }, spec),
        crate::fmt::FMT_KIND_F64 => crate::fmt::fmt_f64(out, f64::from_bits(unsafe { *val }), spec),
        crate::fmt::FMT_KIND_BOOL => crate::fmt::fmt_bool(out, unsafe { *val } != 0, spec),
        crate::fmt::FMT_KIND_STR => {
            let Some(heap) =
                (unsafe { ctx.as_ref().and_then(|c| c.arc_heap.cast::<ArcHeap>().as_ref()) })
            else {
                return STATUS_TRAP_OOB;
            };
            let slots = unsafe { &*val.cast::<[u64; 2]>() };
            let lstr = LunaStr::from_slots(slots);
            let Some(s) = lstr.as_str(heap) else {
                return STATUS_TRAP_OOB;
            };
            crate::fmt::fmt_str(out, s, spec)
        }
        _ => return STATUS_TRAP_OOB,
    };
    if res.is_some() {
        STATUS_OK
    } else {
        STATUS_TRAP_OOM
    }
}

/// Finalizes a `FmtNew` builder into a 2-slot `LunaStr` and frees the temporary buffer.
///
/// # Safety
/// `ctx` and `dst` must be valid, and `buf` must be a live builder from `lunaria_rt_fmt_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_rt_fmt_finish(
    ctx: *mut VmContext,
    buf: u64,
    dst: *mut [u64; 2],
) -> u32 {
    if buf == 0 {
        return STATUS_TRAP_OOB;
    }
    let Some(heap) = (unsafe { arc_heap_mut(ctx) }) else {
        return STATUS_TRAP_OOM;
    };
    let Some(bytes) = (unsafe { heap.take_fmt_builder(buf as usize as *mut Vec<u8>) }) else {
        return STATUS_TRAP_OOB;
    };
    let Ok(s) = std::str::from_utf8(&bytes) else {
        return STATUS_TRAP_OOB;
    };
    let Some(out) = LunaStr::try_from_str(s, heap) else {
        return STATUS_TRAP_OOM;
    };
    unsafe { dst.write(out.slots()) };
    STATUS_OK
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
