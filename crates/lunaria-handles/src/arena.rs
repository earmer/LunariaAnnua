use std::{
    alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error},
    cell::Cell,
    marker::PhantomData,
    mem::needs_drop,
    num::NonZeroUsize,
    ops::{Deref, DerefMut},
    ptr::{self, NonNull},
    slice,
};

const DEFAULT_CAPACITY: usize = 64 * 1024;
const DEFAULT_MAX_BYTES: usize = 64 * 1024 * 1024;
const CHUNK_ALIGNMENT: usize = 16;

/// Metadata for one slab in a chained [`FrameArena`].
#[repr(C)]
pub struct ArenaSlab {
    pub prev: *mut ArenaSlab,
    pub start: *mut u8,
    pub end: *mut u8,
    pub capacity: usize,
}

/// A saved position in a [`FrameArena`] for bulk reclamation.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    owner: NonNull<u8>,
    slab: *mut ArenaSlab,
    ptr: NonNull<u8>,
    generation: u64,
}

/// Exclusive allocation inside a [`FrameArena`]. Never runs `Drop` for `T`.
pub struct FrameBox<'arena, T> {
    ptr: NonNull<T>,
    _marker: PhantomData<&'arena mut T>,
}

impl<T> FrameBox<'_, T> {
    pub const fn as_ptr(&self) -> *mut T {
        self.ptr.as_ptr()
    }
}

impl<T> Deref for FrameBox<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: valid and initialized for the arena's borrow lifetime.
        unsafe { self.ptr.as_ref() }
    }
}

impl<T> DerefMut for FrameBox<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: each non-ZST allocation is disjoint and `&mut self` is exclusive.
        unsafe { self.ptr.as_mut() }
    }
}

/// Chained-slab, downward-bumping allocator for one frame's plain data.
///
/// Layout is `#[repr(C)]` and synchronized with `struct FrameArena` in `vm_context.h`
/// so the C dispatch kernel can perform hot-path bump allocation in 3 instructions.
#[repr(C)]
pub struct FrameArena {
    pub ptr: Cell<NonNull<u8>>,
    pub start: Cell<NonNull<u8>>,
    pub end: Cell<NonNull<u8>>,
    pub current: Cell<*mut ArenaSlab>,
    pub free_slabs: Cell<*mut ArenaSlab>,
    pub initial_cap: usize,
    pub total_bytes: Cell<usize>,
    pub max_total_bytes: usize,
    pub generation: Cell<u64>,
}

const _: () = {
    assert!(std::mem::size_of::<FrameArena>() == 72);
    assert!(std::mem::offset_of!(FrameArena, ptr) == 0);
    assert!(std::mem::offset_of!(FrameArena, start) == 8);
    assert!(std::mem::offset_of!(FrameArena, end) == 16);
    assert!(std::mem::offset_of!(FrameArena, current) == 24);
    assert!(std::mem::offset_of!(FrameArena, free_slabs) == 32);
    assert!(std::mem::offset_of!(FrameArena, initial_cap) == 40);
    assert!(std::mem::offset_of!(FrameArena, total_bytes) == 48);
    assert!(std::mem::offset_of!(FrameArena, max_total_bytes) == 56);
    assert!(std::mem::offset_of!(FrameArena, generation) == 64);
};

// SAFETY: uniquely owns its backing slabs and is `!Sync` (via `Cell`).
unsafe impl Send for FrameArena {}

fn try_alloc_slab(capacity: usize) -> Option<*mut ArenaSlab> {
    let (start, end) = if capacity == 0 {
        let d = NonNull::dangling().as_ptr();
        (d, d)
    } else {
        let layout = Layout::from_size_align(capacity, CHUNK_ALIGNMENT).ok()?;
        // SAFETY: `capacity > 0` and `CHUNK_ALIGNMENT` is a power of two.
        // Zero-initialize every slab so `used_slice()` never reads uninitialized bytes.
        let raw = unsafe { alloc_zeroed(layout) };
        let start = NonNull::new(raw)?.as_ptr();
        // SAFETY: `start` points to an allocation of `capacity` bytes.
        (start, unsafe { start.add(capacity) })
    };
    Some(Box::into_raw(Box::new(ArenaSlab {
        prev: ptr::null_mut(),
        start,
        end,
        capacity,
    })))
}

fn alloc_slab(capacity: usize) -> *mut ArenaSlab {
    try_alloc_slab(capacity).unwrap_or_else(|| {
        handle_alloc_error(Layout::from_size_align(capacity.max(1), CHUNK_ALIGNMENT).unwrap())
    })
}

unsafe fn free_slab(slab: *mut ArenaSlab) {
    // SAFETY: `slab` was created via `Box::into_raw` in `alloc_slab`.
    let boxed = unsafe { Box::from_raw(slab) };
    if let Some(cap) = NonZeroUsize::new(boxed.capacity) {
        // SAFETY: `start` was allocated with `(cap, CHUNK_ALIGNMENT)`.
        unsafe {
            dealloc(boxed.start, Layout::from_size_align_unchecked(cap.get(), CHUNK_ALIGNMENT));
        }
    }
}

impl FrameArena {
    /// Creates a fixed-capacity `FrameArena` (no chaining beyond `capacity`).
    pub fn with_capacity(capacity: usize) -> Self {
        Self::new_inner(capacity, capacity, true)
    }

    /// Creates a chained-slab `FrameArena` starting at `initial_cap` and growing up to
    /// `max_total_bytes` on demand.
    pub fn chained(initial_cap: usize, max_total_bytes: usize) -> Self {
        Self::new_inner(initial_cap, max_total_bytes.max(initial_cap), false)
    }

    fn new_inner(initial_cap: usize, max_total_bytes: usize, _zeroed: bool) -> Self {
        let slab = alloc_slab(initial_cap);
        // SAFETY: `slab` was just allocated.
        let (start, end) =
            unsafe { (NonNull::new_unchecked((*slab).start), NonNull::new_unchecked((*slab).end)) };
        Self {
            ptr: Cell::new(end),
            start: Cell::new(start),
            end: Cell::new(end),
            current: Cell::new(slab),
            free_slabs: Cell::new(ptr::null_mut()),
            initial_cap,
            total_bytes: Cell::new(initial_cap),
            max_total_bytes,
            generation: Cell::new(0),
        }
    }

    /// Allocates raw bytes for `layout` by bumping downward; chains a new slab on overflow
    /// if `max_total_bytes` permits.
    pub fn alloc_layout(&self, layout: Layout) -> Option<NonNull<u8>> {
        if layout.size() == 0 {
            // SAFETY: `Layout::align()` is always a non-zero power of two.
            let p = ptr::without_provenance_mut(layout.align());
            return Some(unsafe { NonNull::new_unchecked(p) });
        }
        let align_mask = layout.align() - 1;
        let cur = self.ptr.get().addr().get();
        if let Some(sub) = cur.checked_sub(layout.size()) {
            let addr = sub & !align_mask;
            if addr >= self.start.get().addr().get() {
                // SAFETY: `addr >= self.start.addr() > 0` and lies within `[start, end)`.
                let ptr = self.start.get().with_addr(unsafe { NonZeroUsize::new_unchecked(addr) });
                self.ptr.set(ptr);
                return Some(ptr);
            }
        }
        self.alloc_layout_slow(layout)
    }

    #[cold]
    #[inline(never)]
    pub fn alloc_layout_slow(&self, layout: Layout) -> Option<NonNull<u8>> {
        let needed = layout.size().checked_add(layout.align())?;
        // Check recycled slabs first.
        let mut prev_ptr: *mut ArenaSlab = ptr::null_mut();
        let mut cand = self.free_slabs.get();
        while !cand.is_null() {
            // SAFETY: `cand` is a valid slab on `free_slabs`.
            let c_ref = unsafe { &mut *cand };
            if c_ref.capacity >= needed {
                // Unlink from free_slabs.
                if prev_ptr.is_null() {
                    self.free_slabs.set(c_ref.prev);
                } else {
                    // SAFETY: `prev_ptr` is a valid slab on `free_slabs`.
                    unsafe { (*prev_ptr).prev = c_ref.prev };
                }
                c_ref.prev = self.current.get();
                self.current.set(cand);
                // SAFETY: slab pointers are non-null.
                let start = unsafe { NonNull::new_unchecked(c_ref.start) };
                let end = unsafe { NonNull::new_unchecked(c_ref.end) };
                self.start.set(start);
                self.end.set(end);
                self.ptr.set(end);
                return self.alloc_layout(layout);
            }
            prev_ptr = cand;
            cand = c_ref.prev;
        }

        // Allocate a new slab if within `max_total_bytes`.
        let cur_total = self.total_bytes.get();
        if cur_total >= self.max_total_bytes {
            return None;
        }
        let remaining = self.max_total_bytes - cur_total;
        let min_cap = needed.next_multiple_of(4096);
        if min_cap > remaining {
            return None;
        }
        // SAFETY: `current` is always non-null.
        let cur_cap = unsafe { (*self.current.get()).capacity };
        let next_cap = cur_cap.saturating_mul(2).max(min_cap).min(remaining);
        let new_slab = try_alloc_slab(next_cap)?;
        // SAFETY: `new_slab` was just allocated.
        unsafe {
            (*new_slab).prev = self.current.get();
            self.current.set(new_slab);
            let start = NonNull::new_unchecked((*new_slab).start);
            let end = NonNull::new_unchecked((*new_slab).end);
            self.start.set(start);
            self.end.set(end);
            self.ptr.set(end);
        }
        self.total_bytes.set(cur_total + next_cap);
        self.alloc_layout(layout)
    }

    /// Allocates and initializes a value, panicking if the arena is exhausted.
    pub fn alloc<T>(&self, value: T) -> FrameBox<'_, T> {
        self.try_alloc(value).expect("FrameArena capacity exhausted")
    }

    /// Attempts to allocate a value without running destructors.
    ///
    /// ```compile_fail
    /// let arena = lunaria_handles::FrameArena::with_capacity(64);
    /// let _ = arena.try_alloc(String::from("not POD"));
    /// ```
    pub fn try_alloc<T>(&self, value: T) -> Option<FrameBox<'_, T>> {
        const { assert!(!needs_drop::<T>(), "FrameArena forbids Drop") };
        let ptr = self.alloc_layout(Layout::new::<T>())?.cast::<T>();
        // SAFETY: `alloc_layout` returned a unique, aligned slot for `T`.
        unsafe { ptr.write(value) };
        Some(FrameBox {
            ptr,
            _marker: PhantomData,
        })
    }

    pub fn capacity(&self) -> usize {
        self.end.get().addr().get() - self.start.get().addr().get()
    }

    /// Total bytes allocated across all slabs in this arena.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes.get()
    }

    /// Bytes consumed from the active slab end, including alignment padding.
    pub fn used(&self) -> usize {
        self.end.get().addr().get() - self.ptr.get().addr().get()
    }

    /// Pointer to the start of the active downward-bump region `[ptr..end)`.
    pub fn used_ptr(&self) -> *const u8 {
        self.ptr.get().as_ptr()
    }

    /// Contiguous byte view of the active downward-bump region `[ptr..end)`.
    pub fn used_slice(&self) -> &[u8] {
        // SAFETY: `ptr` is non-null, aligned for `u8`, and `[ptr..end)` lies within
        // the backing chunk of `used()` bytes (or is empty when `used() == 0`).
        unsafe { slice::from_raw_parts(self.used_ptr(), self.used()) }
    }

    pub fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            owner: self.start.get(),
            slab: self.current.get(),
            ptr: self.ptr.get(),
            generation: self.generation.get(),
        }
    }

    /// Restores a saved position without running destructors, recycling any slabs
    /// allocated after the checkpoint. Rejects stale checkpoints from prior resets.
    pub fn reset_to(&mut self, cp: Checkpoint) {
        assert_eq!(cp.generation, self.generation.get(), "stale FrameArena checkpoint");
        // First validate that `cp.slab` belongs to this arena's active chain before mutating.
        let mut scan = self.current.get();
        while !scan.is_null() && scan != cp.slab {
            // SAFETY: `scan` is a valid slab in the active chain.
            scan = unsafe { (*scan).prev };
        }
        assert!(!scan.is_null(), "checkpoint from another FrameArena");
        // SAFETY: `scan == cp.slab` is a valid slab.
        let (start, end) =
            unsafe { (NonNull::new_unchecked((*scan).start), NonNull::new_unchecked((*scan).end)) };
        assert_eq!(cp.owner, start, "checkpoint from another FrameArena");
        assert!(cp.ptr >= start && cp.ptr <= end, "checkpoint outside FrameArena");

        let mut cur = self.current.get();
        while cur != cp.slab {
            // SAFETY: `cur` is a valid slab in the active chain.
            let prev = unsafe { (*cur).prev };
            unsafe { (*cur).prev = self.free_slabs.get() };
            self.free_slabs.set(cur);
            cur = prev;
        }
        self.current.set(cur);
        self.start.set(start);
        self.end.set(end);
        self.ptr.set(cp.ptr);
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    /// Reclaims all slabs without running destructors, keeping the initial slab active
    /// and recycling overflow slabs for future frames.
    pub fn reset(&mut self) {
        let mut cur = self.current.get();
        // Walk down to the initial slab (where `prev == null`).
        while !cur.is_null() {
            // SAFETY: `cur` is a valid slab in the active chain.
            let prev = unsafe { (*cur).prev };
            if prev.is_null() {
                // Initial slab reached.
                let (start, end) = unsafe {
                    (NonNull::new_unchecked((*cur).start), NonNull::new_unchecked((*cur).end))
                };
                self.current.set(cur);
                self.start.set(start);
                self.end.set(end);
                self.ptr.set(end);
                break;
            }
            unsafe { (*cur).prev = self.free_slabs.get() };
            self.free_slabs.set(cur);
            cur = prev;
        }
        self.generation.set(self.generation.get().wrapping_add(1));
    }
}

impl Default for FrameArena {
    fn default() -> Self {
        Self::chained(DEFAULT_CAPACITY, DEFAULT_MAX_BYTES)
    }
}

impl Drop for FrameArena {
    fn drop(&mut self) {
        let mut cur = self.current.get();
        while !cur.is_null() {
            // SAFETY: `cur` is a valid slab.
            let prev = unsafe { (*cur).prev };
            unsafe { free_slab(cur) };
            cur = prev;
        }
        let mut free = self.free_slabs.get();
        while !free.is_null() {
            // SAFETY: `free` is a valid slab.
            let prev = unsafe { (*free).prev };
            unsafe { free_slab(free) };
            free = prev;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downward_allocation_and_alignment() {
        #[repr(align(64))]
        struct Aligned(u8);
        let arena = FrameArena::with_capacity(256);
        let byte = arena.alloc(7_u8);
        let aligned = arena.alloc(Aligned(9));
        assert_eq!((*byte, aligned.0), (7, 9));
        assert!(aligned.as_ptr().addr() < byte.as_ptr().addr());
        assert_eq!(aligned.as_ptr().addr() % 64, 0);
        assert!(arena.used() >= 65);
    }

    #[test]
    fn reset_and_checkpoint_reuse_addresses() {
        let mut arena = FrameArena::with_capacity(128);
        let first = arena.alloc(11_u64).as_ptr();
        let cp = arena.checkpoint();
        let second = arena.alloc(22_u64).as_ptr();
        assert_eq!(arena.used(), 16);
        arena.reset_to(cp);
        assert_eq!((arena.used(), arena.alloc(33_u64).as_ptr()), (8, second));
        arena.reset();
        assert_eq!((arena.used(), arena.alloc(44_u64).as_ptr()), (0, first));
    }

    #[test]
    fn exhaustion_and_zero_capacity_are_non_destructive() {
        struct Zst;
        let arena = FrameArena::with_capacity(32);
        let cp = arena.checkpoint();
        assert!(arena.try_alloc([0_u64; 8]).is_none());
        assert_eq!(arena.checkpoint(), cp);
        arena.alloc(Zst);
        assert_eq!(arena.used(), 0);
        let empty = FrameArena::with_capacity(0);
        assert_eq!((empty.capacity(), empty.used()), (0, 0));
        assert!(empty.try_alloc(1_u8).is_none());
        empty.alloc(Zst);
        assert_eq!(empty.used(), 0);
    }

    #[test]
    fn chained_slabs_grow_and_recycle_on_reset() {
        let mut arena = FrameArena::chained(64, 16 * 1024);
        let cp = arena.checkpoint();
        // Allocate more than 64 bytes -> chains a new slab.
        for i in 0..20_u64 {
            let b = arena.alloc([i; 4]);
            assert_eq!(b[0], i);
        }
        assert!(arena.total_bytes() > 64);
        let peak = arena.total_bytes();
        arena.reset_to(cp);
        assert_eq!(arena.used(), 0);
        // Re-allocating reuses recycled slabs without growing total_bytes.
        for i in 0..20_u64 {
            let b = arena.alloc([i; 4]);
            assert_eq!(b[0], i);
        }
        assert_eq!(arena.total_bytes(), peak);
        arena.reset();
        assert_eq!(arena.used(), 0);
    }

    #[test]
    #[should_panic(expected = "another FrameArena")]
    fn cross_arena_checkpoint_panics() {
        let mut first = FrameArena::with_capacity(64);
        let second = FrameArena::with_capacity(64);
        first.reset_to(second.checkpoint());
    }

    #[test]
    #[should_panic(expected = "stale FrameArena checkpoint")]
    fn stale_checkpoint_panics_after_reset() {
        let mut arena = FrameArena::with_capacity(64);
        let start = arena.checkpoint();
        arena.alloc(1_u64);
        let branch = arena.checkpoint();
        arena.alloc(2_u64);
        arena.reset_to(start);
        arena.alloc(3_u64);
        arena.alloc(4_u64);
        arena.reset_to(branch);
    }

    #[test]
    #[should_panic(expected = "checkpoint outside FrameArena")]
    fn out_of_bounds_checkpoint_panics() {
        let mut arena = FrameArena::with_capacity(64);
        let beyond_end = arena.end.get().addr().get() + 1;
        let cp = Checkpoint {
            owner: arena.start.get(),
            slab: arena.current.get(),
            ptr: arena.end.get().with_addr(NonZeroUsize::new(beyond_end).unwrap()),
            generation: arena.generation.get(),
        };
        arena.reset_to(cp);
    }

    #[test]
    fn used_ptr_and_slice_on_empty_arenas() {
        let zero = FrameArena::with_capacity(0);
        assert!(!zero.used_ptr().is_null());
        assert_eq!(zero.used_ptr(), zero.end.get().as_ptr().cast_const());
        assert_eq!(zero.used_slice(), &[]);
        assert_eq!(zero.used_slice().as_ptr(), zero.used_ptr());

        let fresh = FrameArena::with_capacity(64);
        assert!(!fresh.used_ptr().is_null());
        assert_eq!(fresh.used_ptr(), fresh.end.get().as_ptr().cast_const());
        assert_eq!(fresh.used_slice(), &[]);
        assert_eq!(fresh.used_slice().as_ptr(), fresh.used_ptr());
    }

    #[test]
    fn used_ptr_and_slice_single_and_multiple_allocations() {
        let arena = FrameArena::with_capacity(128);

        let first = arena.alloc(0x1122_3344_u32);
        assert_eq!(arena.used_ptr(), first.as_ptr().cast::<u8>().cast_const());
        assert_eq!(arena.used_slice().as_ptr(), arena.used_ptr());
        assert_eq!(arena.used_slice().len(), arena.used());
        assert_eq!(arena.used_slice(), &0x1122_3344_u32.to_ne_bytes());

        let second = arena.alloc(0x5566_7788_u32);
        assert_eq!(arena.used_ptr(), second.as_ptr().cast::<u8>().cast_const());
        assert_eq!(arena.used_slice().as_ptr(), arena.used_ptr());
        assert_eq!(arena.used_slice().len(), arena.used());
        assert_eq!(arena.used(), 8);

        let mut expected = [0_u8; 8];
        expected[..4].copy_from_slice(&0x5566_7788_u32.to_ne_bytes());
        expected[4..].copy_from_slice(&0x1122_3344_u32.to_ne_bytes());
        assert_eq!(arena.used_slice(), &expected);
    }

    #[test]
    fn used_slice_includes_initialized_alignment_padding() {
        let arena = FrameArena::with_capacity(128);
        let tail = arena.alloc(0xAB_u8);
        let aligned = arena.alloc(0x0102_0304_0506_0708_u64);

        let slice = arena.used_slice();
        assert_eq!(slice.as_ptr(), arena.used_ptr());
        assert_eq!(slice.as_ptr(), aligned.as_ptr().cast::<u8>().cast_const());
        assert_eq!(slice.len(), arena.used());
        assert_eq!(slice.len(), 16);

        let tail_offset = tail.as_ptr().addr() - aligned.as_ptr().addr();
        assert_eq!(tail_offset, 15);
        assert_eq!(&slice[..8], &0x0102_0304_0506_0708_u64.to_ne_bytes());
        assert_eq!(&slice[8..15], &[0_u8; 7]);
        assert_eq!(slice[15], 0xAB);
    }

    #[test]
    fn used_ptr_and_slice_across_checkpoint_and_reset() {
        let mut arena = FrameArena::with_capacity(64);
        let end_ptr = arena.used_ptr();

        let first_val = 0xAA_u8;
        arena.alloc(first_val);
        let cp = arena.checkpoint();
        let cp_ptr = arena.used_ptr();
        assert_eq!(arena.used_slice(), &[first_val]);

        let second_val = 0xBB_u8;
        arena.alloc(second_val);
        assert_eq!(arena.used_slice(), &[second_val, first_val]);
        assert!(arena.used_ptr() < cp_ptr);

        arena.reset_to(cp);
        assert_eq!(arena.used_ptr(), cp_ptr);
        assert_eq!(arena.used_slice(), &[first_val]);

        arena.reset();
        assert_eq!(arena.used_ptr(), end_ptr);
        assert_eq!(arena.used_slice(), &[]);

        let replacement = 0xCC_u8;
        let ptr = arena.alloc(replacement).as_ptr().cast_const();
        assert_eq!(arena.used_ptr(), ptr);
        assert_eq!(arena.used_slice(), &[replacement]);
    }
}
