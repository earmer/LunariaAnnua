//! C ABI (`extern "C"`) exports for Rust and Go hosts.
//!
//! Follows the unidirectional zero-copy rule (`SPECIFICATION.md` §6.4):
//! all memory is owned by Rust (`FrameArena`) and exposed as raw pointers to hosts.

use crate::ui::{LunariaLayoutRect, LunariaUiStyle, compute_ui_layout};
use lunaria_handles::FrameArena;
use std::alloc::Layout;
use std::ptr;

/// Opaque C handle wrapping a [`FrameArena`].
pub struct LunariaArena {
    inner: FrameArena,
}

/// FFI status code: success.
pub const LUNARIA_OK: i32 = 0;
/// FFI status code: invalid argument (null pointer, invalid parent, etc.).
pub const LUNARIA_ERR_INVALID_ARG: i32 = -1;
/// FFI status code: layout computation failed.
pub const LUNARIA_ERR_LAYOUT: i32 = -2;

/// Creates a new [`LunariaArena`] with `capacity` bytes (or default capacity if `capacity == 0`).
///
/// The caller owns the returned pointer and must release it with [`lunaria_arena_destroy`].
#[unsafe(no_mangle)]
pub extern "C" fn lunaria_arena_create(capacity: usize) -> *mut LunariaArena {
    let inner = if capacity == 0 {
        FrameArena::default()
    } else {
        FrameArena::with_capacity(capacity)
    };
    Box::into_raw(Box::new(LunariaArena {
        inner,
    }))
}

/// Destroys a [`LunariaArena`] previously created by [`lunaria_arena_create`].
///
/// Passing null is a safe no-op.
///
/// # Safety
/// `arena` must be either null or a live pointer returned by [`lunaria_arena_create`]
/// that has not already been destroyed, with no active aliases.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_arena_destroy(arena: *mut LunariaArena) {
    if arena.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `arena` was allocated by `Box::into_raw` in `lunaria_arena_create`
    // and is uniquely owned here.
    unsafe {
        drop(Box::from_raw(arena));
    }
}

/// Resets the arena, reclaiming all allocated bytes without running destructors.
///
/// Passing null is a safe no-op.
///
/// # Safety
/// `arena` must be either null or a valid, exclusively accessed [`LunariaArena`] pointer,
/// and no host slices previously allocated from it may be accessed after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_arena_reset(arena: *mut LunariaArena) {
    if arena.is_null() {
        return;
    }
    // SAFETY: Caller guarantees exclusive access to a live `LunariaArena`.
    let arena = unsafe { &mut *arena };
    arena.inner.reset();
}

/// Returns the number of bytes currently used in `arena`, or `0` if `arena` is null.
///
/// # Safety
/// `arena` must be either null or a valid pointer to a live [`LunariaArena`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_arena_used_len(arena: *const LunariaArena) -> usize {
    if arena.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `arena` is a valid pointer to a live `LunariaArena`.
    let arena = unsafe { &*arena };
    arena.inner.used()
}

/// Returns the total byte capacity of `arena`, or `0` if `arena` is null.
///
/// # Safety
/// `arena` must be either null or a valid pointer to a live [`LunariaArena`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_arena_capacity(arena: *const LunariaArena) -> usize {
    if arena.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `arena` is a valid pointer to a live `LunariaArena`.
    let arena = unsafe { &*arena };
    arena.inner.capacity()
}

/// Allocates a zero-initialized slice of `count` elements of `(elem_size, elem_align)` inside
/// `arena`. Returns null on null `arena`, invalid alignment, overflow, or OOM.
///
/// # Safety
/// `arena` must be either null or a valid pointer to a live [`LunariaArena`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_alloc_slice(
    arena: *mut LunariaArena,
    elem_size: usize,
    elem_align: usize,
    count: usize,
) -> *mut u8 {
    if arena.is_null() || !elem_align.is_power_of_two() {
        return ptr::null_mut();
    }
    let Some(total_size) = elem_size.checked_mul(count) else {
        return ptr::null_mut();
    };
    let Ok(layout) = Layout::from_size_align(total_size, elem_align) else {
        return ptr::null_mut();
    };
    // SAFETY: Caller guarantees `arena` is a valid pointer to a live `LunariaArena`.
    let arena = unsafe { &*arena };
    let Some(ptr) = arena.inner.alloc_layout(layout) else {
        return ptr::null_mut();
    };
    if total_size > 0 {
        // SAFETY: `alloc_layout` returned a valid, writable region of `total_size` bytes.
        unsafe {
            ptr::write_bytes(ptr.as_ptr(), 0, total_size);
        }
    }
    ptr.as_ptr()
}

/// Computes UI layout for `node_count` nodes and writes the resulting rectangles to `out_rects`.
///
/// Returns `LUNARIA_OK` (0) on success, or a negative error code on failure.
///
/// # Safety
/// When `node_count > 0`, `styles`, `parents`, and `out_rects` must be valid, properly aligned
/// pointers for `node_count` elements, and `out_rects` must be writable and non-overlapping
/// with `styles` and `parents`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lunaria_compute_ui_layout(
    styles: *const LunariaUiStyle,
    parents: *const i32,
    node_count: usize,
    viewport_width: f32,
    viewport_height: f32,
    out_rects: *mut LunariaLayoutRect,
) -> i32 {
    if node_count == 0 {
        return LUNARIA_OK;
    }
    if styles.is_null() || parents.is_null() || out_rects.is_null() {
        return LUNARIA_ERR_INVALID_ARG;
    }
    // SAFETY: Caller guarantees `styles` and `parents` are valid for `node_count` elements.
    let styles_slice = unsafe { std::slice::from_raw_parts(styles, node_count) };
    // SAFETY: Caller guarantees `parents` is valid for `node_count` elements.
    let parents_slice = unsafe { std::slice::from_raw_parts(parents, node_count) };

    let rects =
        match compute_ui_layout(styles_slice, parents_slice, viewport_width, viewport_height) {
            Ok(rects) => rects,
            Err(_) => return LUNARIA_ERR_LAYOUT,
        };

    // SAFETY: Caller guarantees `out_rects` is valid and writable for `node_count` elements.
    let out_slice = unsafe { std::slice::from_raw_parts_mut(out_rects, node_count) };
    out_slice.copy_from_slice(&rects);
    LUNARIA_OK
}
