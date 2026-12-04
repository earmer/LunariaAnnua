//! Non-atomic `u32` intrusive ARC heap, `ArcArray`, O(1) open-addressing `ArcMap`,
//! `SlotMap` weak references, and 14-byte SSO strings.

use std::{
    alloc::{Layout, alloc, alloc_zeroed, dealloc},
    ptr, str,
};

use lunaria_handles::{HandleKey, SlotMap};

/// Maximum inline byte length for Small String Optimization (SSO).
pub const SSO_MAX_LEN: usize = 14;

const HEAP_STR_TAG: u8 = 0xFF;

pub const ARC_KIND_BYTES: u8 = 0;
pub const ARC_KIND_STRUCT: u8 = 1;
pub const ARC_KIND_ARRAY: u8 = 2;
pub const ARC_KIND_MAP: u8 = 3;
pub const ARC_KIND_STRING: u8 = 4;

pub const ARC_FLAG_HAS_WEAK: u8 = 1;
pub const ARC_FLAG_HAS_RC_FIELDS: u8 = 2;
pub const ARC_FLAG_IMMORTAL: u8 = 4;
pub const ARC_FLAG_INLINE_DATA: u8 = 8;

pub const MAP_CTRL_EMPTY: u8 = 0x00;
pub const MAP_CTRL_TOMBSTONE: u8 = 0x01;

/// 32-byte intrusive `#[repr(C)]` ARC header synchronized with `csrc/vm_context.h`.
#[repr(C)]
pub struct ArcHeader {
    pub rc: u32,
    pub kind: u8,
    pub flags: u8,
    pub drop_desc_idx: u16,
    pub weak_key: u64,
    pub prev: *mut ArcHeader,
    pub next: *mut ArcHeader,
}

/// Public alias for backward compatibility.
pub type ArcObject = ArcHeader;

/// `#[repr(C)]` header for `ARC_KIND_BYTES`, `ARC_KIND_STRUCT`, and `ARC_KIND_STRING`.
/// Payload bytes immediately follow at offset 48 (16-byte aligned).
#[repr(C)]
pub struct ArcBytes {
    pub header: ArcHeader,
    pub byte_len: usize,
    pub _pad: usize,
}

/// 64-byte `#[repr(C)]` dynamic/fixed-capacity array synchronized with `csrc/vm_context.h`.
#[repr(C)]
pub struct ArcArray {
    pub header: ArcHeader,
    pub data: *mut u64,
    pub len: u32,
    pub cap: u32,
    pub elem_width: u32,
    pub arr_flags: u32,
    pub _pad: u64,
}

/// 64-byte `#[repr(C)]` O(1) open-addressing hash map synchronized with `csrc/vm_context.h`.
#[repr(C)]
pub struct ArcMap {
    pub header: ArcHeader,
    pub ctrl: *mut u8,
    pub entries: *mut u64,
    pub len: u32,
    pub cap_mask: u32,
    pub tombstones: u32,
    pub key_kind: u8,
    pub val_width: u8,
    pub entry_stride: u8,
    pub _pad: u8,
}

const _: () = {
    assert!(std::mem::size_of::<ArcHeader>() == 32);
    assert!(std::mem::offset_of!(ArcHeader, rc) == 0);
    assert!(std::mem::offset_of!(ArcHeader, kind) == 4);
    assert!(std::mem::offset_of!(ArcHeader, flags) == 5);
    assert!(std::mem::offset_of!(ArcHeader, drop_desc_idx) == 6);
    assert!(std::mem::offset_of!(ArcHeader, weak_key) == 8);
    assert!(std::mem::offset_of!(ArcHeader, prev) == 16);
    assert!(std::mem::offset_of!(ArcHeader, next) == 24);

    assert!(std::mem::size_of::<ArcBytes>() == 48);
    assert!(std::mem::offset_of!(ArcBytes, byte_len) == 32);

    assert!(std::mem::size_of::<ArcArray>() == 64);
    assert!(std::mem::offset_of!(ArcArray, data) == 32);
    assert!(std::mem::offset_of!(ArcArray, len) == 40);
    assert!(std::mem::offset_of!(ArcArray, cap) == 44);
    assert!(std::mem::offset_of!(ArcArray, elem_width) == 48);
    assert!(std::mem::offset_of!(ArcArray, arr_flags) == 52);

    assert!(std::mem::size_of::<ArcMap>() == 64);
    assert!(std::mem::offset_of!(ArcMap, ctrl) == 32);
    assert!(std::mem::offset_of!(ArcMap, entries) == 40);
    assert!(std::mem::offset_of!(ArcMap, len) == 48);
    assert!(std::mem::offset_of!(ArcMap, cap_mask) == 52);
    assert!(std::mem::offset_of!(ArcMap, tombstones) == 56);
    assert!(std::mem::offset_of!(ArcMap, key_kind) == 60);
    assert!(std::mem::offset_of!(ArcMap, val_width) == 61);
    assert!(std::mem::offset_of!(ArcMap, entry_stride) == 62);
};

impl ArcHeader {
    const fn new(kind: u8) -> Self {
        Self {
            rc: 1,
            kind,
            flags: 0,
            drop_desc_idx: 0,
            weak_key: 0,
            prev: ptr::null_mut(),
            next: ptr::null_mut(),
        }
    }

    pub fn ref_count(&self) -> u32 {
        self.rc
    }
}

#[inline]
pub fn hash_u64(k: u64) -> u64 {
    let mut x = k.wrapping_mul(0x517cc1b727220a95);
    x ^= x >> 32;
    x
}

#[inline]
pub fn h2_tag(hash: u64) -> u8 {
    0x80 | ((hash >> 57) as u8)
}

/// Bitmasks of u64 slot offsets containing child ARC handles (`arc_mask`) or
/// 2-slot `LunaStr` values (`str_mask`, bit set at the `lo` slot index).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DropDesc {
    pub arc_mask: u64,
    pub str_mask: u64,
}

impl DropDesc {
    pub const POD: Self = Self {
        arc_mask: 0,
        str_mask: 0,
    };

    #[inline]
    pub const fn is_pod(self) -> bool {
        self.arc_mask == 0 && self.str_mask == 0
    }
}

/// Non-atomic `u32` intrusive ARC heap integrated with [`SlotMap`] for weak references.
///
/// Tracks all live objects via an O(1) intrusive doubly-linked list (zero HashMap overhead).
pub struct ArcHeap {
    head: *mut ArcHeader,
    live_count: usize,
    allocated_bytes: usize,
    max_heap_bytes: usize,
    weak_slots: SlotMap<*mut ArcHeader>,
    /// Drop descriptors describing child ARC/string slots (index 0 = POD).
    drop_descs: Vec<DropDesc>,
    drop_worklist: Vec<*mut ArcHeader>,
    /// In-flight `OP_FMT_NEW` string builders, reclaimed on trap or `ArcHeap::drop`.
    fmt_builders: Vec<*mut Vec<u8>>,
}

// SAFETY: `ArcHeap` uniquely owns all allocations on its intrusive list.
unsafe impl Send for ArcHeap {}

impl ArcHeap {
    pub fn new() -> Self {
        Self::with_max_bytes(usize::MAX)
    }

    /// Creates an [`ArcHeap`] enforcing a `max_heap_bytes` cap (returning `None` on OOM).
    pub fn with_max_bytes(max_heap_bytes: usize) -> Self {
        Self {
            head: ptr::null_mut(),
            live_count: 0,
            allocated_bytes: 0,
            max_heap_bytes,
            weak_slots: SlotMap::new(),
            drop_descs: vec![DropDesc::POD],
            drop_worklist: Vec::new(),
            fmt_builders: Vec::new(),
        }
    }

    /// Allocates a tracked `f"..."` string builder freed automatically on trap or heap drop.
    pub fn alloc_fmt_builder(&mut self) -> *mut Vec<u8> {
        let ptr = Box::into_raw(Box::new(Vec::with_capacity(64)));
        self.fmt_builders.push(ptr);
        ptr
    }

    /// Removes and returns a live `f"..."` string builder created by [`Self::alloc_fmt_builder`].
    ///
    /// # Safety
    /// `ptr` must be a valid pointer returned by `alloc_fmt_builder` on this heap.
    pub unsafe fn take_fmt_builder(&mut self, ptr: *mut Vec<u8>) -> Option<Box<Vec<u8>>> {
        let pos = self.fmt_builders.iter().rposition(|&p| p == ptr)?;
        self.fmt_builders.swap_remove(pos);
        // SAFETY: `ptr` was created via `Box::into_raw` in `alloc_fmt_builder` and just removed.
        Some(unsafe { Box::from_raw(ptr) })
    }

    /// Number of currently in-flight `f"..."` string builders.
    pub fn live_fmt_builders(&self) -> usize {
        self.fmt_builders.len()
    }

    /// Frees all in-flight `f"..."` string builders (called on VM trap and `ArcHeap::drop`).
    pub fn clear_fmt_builders(&mut self) {
        for ptr in self.fmt_builders.drain(..) {
            // SAFETY: every pointer in `fmt_builders` was created via `Box::into_raw`.
            unsafe { drop(Box::from_raw(ptr)) };
        }
    }

    /// Frees all live ARC objects, weak slots, and in-flight `f"..."` builders,
    /// resetting the heap to empty (called on VM trap and `ArcHeap::drop`).
    pub fn clear(&mut self) {
        self.clear_fmt_builders();
        let mut cur = self.head;
        while !cur.is_null() {
            // SAFETY: every node on `self.head` was allocated by `self`.
            unsafe {
                let next = (*cur).next;
                let freed = free_arc_object(cur);
                self.allocated_bytes = self.allocated_bytes.saturating_sub(freed);
                cur = next;
            }
        }
        self.head = ptr::null_mut();
        self.live_count = 0;
        self.allocated_bytes = 0;
        self.weak_slots = SlotMap::new();
        self.drop_worklist.clear();
    }

    #[inline]
    fn try_reserve_bytes(&mut self, bytes: usize) -> Option<()> {
        let next = self.allocated_bytes.checked_add(bytes)?;
        if next > self.max_heap_bytes {
            return None;
        }
        self.allocated_bytes = next;
        Some(())
    }

    /// Registers a 64-bit slot bitmask describing which u64 slots of an object/element hold
    /// child ARC pointers, returning its `drop_desc_idx`.
    pub fn register_drop_mask(&mut self, mask: u64) -> Option<u16> {
        self.register_drop_desc(DropDesc {
            arc_mask: mask,
            str_mask: 0,
        })
    }

    /// Registers a [`DropDesc`] describing child ARC handle and `LunaStr` slots.
    pub fn register_drop_desc(&mut self, desc: DropDesc) -> Option<u16> {
        if desc.is_pod() {
            return Some(0);
        }
        if let Some(pos) = self.drop_descs.iter().position(|&d| d == desc) {
            return Some(pos as u16);
        }
        let idx = u16::try_from(self.drop_descs.len()).ok()?;
        self.drop_descs.push(desc);
        Some(idx)
    }

    /// Marks `hdr` as containing child ARC handles at the u64 slots indicated by `child_mask`.
    ///
    /// # Safety
    /// `hdr` must point to a live `ArcHeader` in this heap.
    pub unsafe fn set_drop_mask(&mut self, hdr: *mut ArcHeader, child_mask: u64) {
        // SAFETY: caller guarantees `hdr` is live.
        unsafe {
            let _ = self.set_drop_desc(
                hdr,
                DropDesc {
                    arc_mask: child_mask,
                    str_mask: 0,
                },
            );
        }
    }

    /// Marks `hdr` as containing child ARC handles and/or `LunaStr` fields per `desc`.
    /// Returns `false` if the `drop_descs` table is full.
    ///
    /// # Safety
    /// `hdr` must point to a live `ArcHeader` in this heap.
    pub unsafe fn set_drop_desc(&mut self, hdr: *mut ArcHeader, desc: DropDesc) -> bool {
        if hdr.is_null() || desc.is_pod() {
            return true;
        }
        let Some(idx) = self.register_drop_desc(desc) else {
            return false;
        };
        // SAFETY: caller guarantees `hdr` is live.
        unsafe {
            (*hdr).drop_desc_idx = idx;
            (*hdr).flags |= ARC_FLAG_HAS_RC_FIELDS;
        }
        true
    }

    /// Number of currently live heap objects.
    pub fn live_count(&self) -> usize {
        self.live_count
    }

    /// Total heap bytes currently tracked as allocated.
    pub fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }

    #[inline]
    unsafe fn link(&mut self, hdr: *mut ArcHeader) {
        // SAFETY: `hdr` is a freshly allocated, unlinked `ArcHeader`.
        unsafe {
            (*hdr).prev = ptr::null_mut();
            (*hdr).next = self.head;
            if !self.head.is_null() {
                (*self.head).prev = hdr;
            }
            self.head = hdr;
        }
        self.live_count += 1;
    }

    #[inline]
    unsafe fn unlink(&mut self, hdr: *mut ArcHeader) {
        // SAFETY: `hdr` is currently linked in `self.head`.
        unsafe {
            let prev = (*hdr).prev;
            let next = (*hdr).next;
            if !prev.is_null() {
                (*prev).next = next;
            } else {
                self.head = next;
            }
            if !next.is_null() {
                (*next).prev = prev;
            }
            (*hdr).prev = ptr::null_mut();
            (*hdr).next = ptr::null_mut();
        }
        self.live_count -= 1;
    }

    fn try_alloc_bytes_raw(
        &mut self,
        size: usize,
        zeroed: bool,
        kind: u8,
    ) -> Option<*mut ArcHeader> {
        let total = std::mem::size_of::<ArcBytes>().checked_add(size)?;
        self.try_reserve_bytes(total)?;
        let layout = Layout::from_size_align(total, 16).ok()?;
        // SAFETY: `total >= 48` and alignment is 16.
        let raw = unsafe {
            if zeroed {
                alloc_zeroed(layout)
            } else {
                alloc(layout)
            }
        };
        if raw.is_null() {
            self.allocated_bytes = self.allocated_bytes.saturating_sub(total);
            return None;
        }
        let obj = raw.cast::<ArcBytes>();
        // SAFETY: `obj` is freshly allocated with space for `ArcBytes + size`.
        unsafe {
            ptr::write(
                obj,
                ArcBytes {
                    header: ArcHeader::new(kind),
                    byte_len: size,
                    _pad: 0,
                },
            );
            self.link(&raw mut (*obj).header);
        }
        Some(raw.cast::<ArcHeader>())
    }

    /// Fallibly allocates a zero-initialized ARC object of `size` bytes with `rc = 1`.
    pub fn try_alloc_zeroed(&mut self, size: usize) -> Option<*mut ArcHeader> {
        self.try_alloc_bytes_raw(size, true, ARC_KIND_BYTES)
    }

    /// Allocates a zero-initialized ARC object of `size` bytes with `rc = 1`.
    pub fn alloc_zeroed(&mut self, size: usize) -> *mut ArcHeader {
        self.try_alloc_zeroed(size).expect("ARC heap OOM")
    }

    /// Allocates an ARC object copying `payload` bytes with `rc = 1`.
    pub fn alloc_bytes(&mut self, payload: Vec<u8>) -> *mut ArcHeader {
        let size = payload.len();
        let hdr = self.try_alloc_bytes_raw(size, false, ARC_KIND_BYTES).expect("ARC heap OOM");
        if size > 0 {
            // SAFETY: `hdr` has `size` writable payload bytes after `ArcBytes`.
            unsafe {
                ptr::copy_nonoverlapping(
                    payload.as_ptr(),
                    hdr.cast::<u8>().add(std::mem::size_of::<ArcBytes>()),
                    size,
                );
            }
        }
        hdr
    }

    /// Fallibly allocates an empty `ArcArray` with the given element slot width.
    pub fn try_alloc_array(&mut self, width: u8) -> Option<*mut ArcHeader> {
        let total = std::mem::size_of::<ArcArray>();
        self.try_reserve_bytes(total)?;
        let raw = unsafe { alloc(Layout::new::<ArcArray>()) };
        if raw.is_null() {
            self.allocated_bytes = self.allocated_bytes.saturating_sub(total);
            return None;
        }
        let arr = raw.cast::<ArcArray>();
        // SAFETY: `arr` is freshly allocated.
        unsafe {
            ptr::write(
                arr,
                ArcArray {
                    header: ArcHeader::new(ARC_KIND_ARRAY),
                    data: ptr::null_mut(),
                    len: 0,
                    cap: 0,
                    elem_width: u32::from(width),
                    arr_flags: 0,
                    _pad: 0,
                },
            );
            self.link(&raw mut (*arr).header);
        }
        Some(raw.cast::<ArcHeader>())
    }

    /// Allocates an empty `ArcArray` with the given element slot width.
    pub fn alloc_array(&mut self, width: u8) -> *mut ArcHeader {
        self.try_alloc_array(width).expect("ARC heap OOM")
    }

    /// Appends one element of `width` slots to `arr`, growing its backing buffer if needed.
    ///
    /// # Safety
    /// `arr` must point to a live `ArcArray` and `slots` must be valid for `width` `u64`s.
    #[allow(clippy::result_unit_err)]
    pub unsafe fn array_push(
        &mut self,
        arr: *mut ArcArray,
        slots: *const u64,
        width: u8,
    ) -> Result<(), ()> {
        // SAFETY: caller guarantees `arr` is a live `ArcArray`.
        let a = unsafe { &mut *arr };
        if u32::from(width) != a.elem_width {
            return Err(());
        }
        if a.len == u32::MAX {
            return Err(());
        }
        if a.len == a.cap {
            let new_cap = if a.cap == 0 {
                8
            } else {
                a.cap.saturating_mul(2)
            };
            if new_cap <= a.cap {
                return Err(());
            }
            let w = a.elem_width as usize;
            let new_slots = (new_cap as usize).checked_mul(w).ok_or(())?;
            let new_layout = Layout::array::<u64>(new_slots).map_err(|_| ())?;
            let new_bytes = new_layout.size();
            self.try_reserve_bytes(new_bytes).ok_or(())?;
            let new_data = unsafe { alloc(new_layout) }.cast::<u64>();
            if new_data.is_null() {
                self.allocated_bytes = self.allocated_bytes.saturating_sub(new_bytes);
                return Err(());
            }
            if !a.data.is_null() && a.len > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(a.data, new_data, (a.len as usize) * w);
                }
            }
            if !a.data.is_null() && (a.header.flags & ARC_FLAG_INLINE_DATA) == 0 {
                let old_slots = (a.cap as usize).checked_mul(w).ok_or(())?;
                if let Ok(old_layout) = Layout::array::<u64>(old_slots) {
                    self.allocated_bytes = self.allocated_bytes.saturating_sub(old_layout.size());
                    unsafe { dealloc(a.data.cast::<u8>(), old_layout) };
                }
            }
            a.header.flags &= !ARC_FLAG_INLINE_DATA;
            a.data = new_data;
            a.cap = new_cap;
        }
        let w = a.elem_width as usize;
        // SAFETY: `a.len < a.cap` so `a.data + a.len * w` has room for `w` u64s.
        unsafe {
            ptr::copy_nonoverlapping(slots, a.data.add((a.len as usize) * w), w);
        }
        a.len += 1;
        Ok(())
    }

    /// Fallibly allocates an empty O(1) open-addressing `ArcMap`.
    pub fn try_alloc_map(&mut self, key_kind: u8, val_width: u8) -> Option<*mut ArcHeader> {
        let key_width: u8 = if key_kind == 0 {
            1
        } else {
            2
        };
        let entry_stride = key_width.checked_add(val_width)?;
        let total = std::mem::size_of::<ArcMap>();
        self.try_reserve_bytes(total)?;
        let raw = unsafe { alloc(Layout::new::<ArcMap>()) };
        if raw.is_null() {
            self.allocated_bytes = self.allocated_bytes.saturating_sub(total);
            return None;
        }
        let map = raw.cast::<ArcMap>();
        unsafe {
            ptr::write(
                map,
                ArcMap {
                    header: ArcHeader::new(ARC_KIND_MAP),
                    ctrl: ptr::null_mut(),
                    entries: ptr::null_mut(),
                    len: 0,
                    cap_mask: 0,
                    tombstones: 0,
                    key_kind,
                    val_width,
                    entry_stride,
                    _pad: 0,
                },
            );
            self.link(&raw mut (*map).header);
        }
        Some(raw.cast::<ArcHeader>())
    }

    /// Allocates an empty O(1) open-addressing `ArcMap`.
    pub fn alloc_map(&mut self, key_kind: u8, val_width: u8) -> *mut ArcHeader {
        self.try_alloc_map(key_kind, val_width).expect("ARC heap OOM")
    }

    /// Inserts or updates a scalar `u64` key in an `ArcMap`.
    ///
    /// # Safety
    /// `map` must be a live `ArcMap` with `key_kind == 0`, and `val` valid for `val_width` slots.
    #[allow(clippy::result_unit_err)]
    pub unsafe fn map_insert_u64(
        &mut self,
        map: *mut ArcMap,
        key: u64,
        val: *const u64,
    ) -> Result<(), ()> {
        let m = unsafe { &mut *map };
        // Grow at 7/8 load factor.
        let cap: u64 = if m.ctrl.is_null() {
            0
        } else {
            u64::from(m.cap_mask) + 1
        };
        let used = u64::from(m.len) + u64::from(m.tombstones) + 1;
        if cap == 0 || used * 8 >= cap * 7 {
            let new_cap = if cap == 0 {
                16
            } else {
                u32::try_from(cap.checked_mul(2).ok_or(())?).map_err(|_| ())?
            };
            unsafe { self.map_rehash_u64(m, new_cap)? };
        }
        let h = hash_u64(key);
        let tag = h2_tag(h);
        let mask = m.cap_mask as usize;
        let stride = m.entry_stride as usize;
        let vw = m.val_width as usize;
        let mut idx = (h as usize) & mask;
        let mut first_tomb: Option<usize> = None;
        loop {
            let c = unsafe { *m.ctrl.add(idx) };
            if c == MAP_CTRL_EMPTY {
                let dst = first_tomb.unwrap_or(idx);
                if first_tomb.is_some() {
                    m.tombstones -= 1;
                }
                unsafe {
                    *m.ctrl.add(dst) = tag;
                    let slot = m.entries.add(dst * stride);
                    *slot = key;
                    if vw > 0 {
                        ptr::copy_nonoverlapping(val, slot.add(1), vw);
                    }
                }
                m.len += 1;
                return Ok(());
            } else if c == MAP_CTRL_TOMBSTONE {
                if first_tomb.is_none() {
                    first_tomb = Some(idx);
                }
            } else if c == tag {
                let slot = unsafe { m.entries.add(idx * stride) };
                if unsafe { *slot } == key {
                    if vw > 0 {
                        unsafe { ptr::copy_nonoverlapping(val, slot.add(1), vw) };
                    }
                    return Ok(());
                }
            }
            idx = (idx + 1) & mask;
        }
    }

    unsafe fn map_rehash_u64(&mut self, m: &mut ArcMap, new_cap: u32) -> Result<(), ()> {
        let nc = new_cap as usize;
        let stride = m.entry_stride as usize;
        let entries_slots = nc.checked_mul(stride).ok_or(())?;
        let ctrl_layout = Layout::array::<u8>(nc).map_err(|_| ())?;
        let entries_layout = Layout::array::<u64>(entries_slots).map_err(|_| ())?;
        let new_bytes = ctrl_layout.size().checked_add(entries_layout.size()).ok_or(())?;
        self.try_reserve_bytes(new_bytes).ok_or(())?;
        let new_ctrl = unsafe { alloc_zeroed(ctrl_layout) };
        if new_ctrl.is_null() {
            self.allocated_bytes = self.allocated_bytes.saturating_sub(new_bytes);
            return Err(());
        }
        let new_entries = unsafe { alloc(entries_layout) }.cast::<u64>();
        if new_entries.is_null() {
            unsafe { dealloc(new_ctrl, ctrl_layout) };
            self.allocated_bytes = self.allocated_bytes.saturating_sub(new_bytes);
            return Err(());
        }
        let new_mask = nc - 1;
        if !m.ctrl.is_null() {
            let old_cap = usize::try_from(u64::from(m.cap_mask) + 1).map_err(|_| ())?;
            for i in 0..old_cap {
                let c = unsafe { *m.ctrl.add(i) };
                if c >= 0x80 {
                    let old_slot = unsafe { m.entries.add(i * stride) };
                    let key = unsafe { *old_slot };
                    let h = hash_u64(key);
                    let mut idx = (h as usize) & new_mask;
                    while unsafe { *new_ctrl.add(idx) } != MAP_CTRL_EMPTY {
                        idx = (idx + 1) & new_mask;
                    }
                    unsafe {
                        *new_ctrl.add(idx) = c;
                        ptr::copy_nonoverlapping(old_slot, new_entries.add(idx * stride), stride);
                    }
                }
            }
            if let Ok(old_ctrl_layout) = Layout::array::<u8>(old_cap) {
                self.allocated_bytes = self.allocated_bytes.saturating_sub(old_ctrl_layout.size());
                unsafe { dealloc(m.ctrl, old_ctrl_layout) };
            }
            if let Some(old_slots) = old_cap.checked_mul(stride)
                && let Ok(old_entries_layout) = Layout::array::<u64>(old_slots)
            {
                self.allocated_bytes =
                    self.allocated_bytes.saturating_sub(old_entries_layout.size());
                unsafe { dealloc(m.entries.cast::<u8>(), old_entries_layout) };
            }
        }
        m.ctrl = new_ctrl;
        m.entries = new_entries;
        m.cap_mask = new_cap - 1;
        m.tombstones = 0;
        Ok(())
    }

    /// Borrows the payload of a live `ARC_KIND_BYTES`/`ARC_KIND_STRUCT`/`ARC_KIND_STRING` object.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn payload(&self, ptr: *const ArcHeader) -> Option<&[u8]> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: caller passes a live `ArcBytes` pointer.
        unsafe {
            if (*ptr).kind == ARC_KIND_ARRAY || (*ptr).kind == ARC_KIND_MAP {
                return None;
            }
            let obj = ptr.cast::<ArcBytes>();
            let len = (*obj).byte_len;
            let data = ptr.cast::<u8>().add(std::mem::size_of::<ArcBytes>());
            Some(std::slice::from_raw_parts(data, len))
        }
    }

    /// Returns the current reference count of a live object.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn ref_count(&self, ptr: *const ArcHeader) -> Option<u32> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: caller passes a live `ArcHeader` pointer.
        Some(unsafe { (*ptr).rc })
    }

    /// Increments the non-atomic `u32` reference count. No-op for null or immortal pointers.
    /// Saturates to `ARC_FLAG_IMMORTAL` at `u32::MAX` to prevent wraparound UAF.
    #[inline]
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn rc_inc(&mut self, ptr: *mut ArcHeader) {
        if ptr.is_null() {
            return;
        }
        // SAFETY: `ptr` is a live `ArcHeader`.
        unsafe {
            if ((*ptr).flags & ARC_FLAG_IMMORTAL) == 0 {
                if (*ptr).rc == u32::MAX {
                    (*ptr).flags |= ARC_FLAG_IMMORTAL;
                } else {
                    (*ptr).rc += 1;
                }
            }
        }
    }

    /// Decrements the reference count and immediately frees the object when `rc == 0`,
    /// invalidating any associated `SlotMap` weak handle.
    #[inline]
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn rc_dec(&mut self, ptr: *mut ArcHeader) {
        if ptr.is_null() {
            return;
        }
        // SAFETY: `ptr` is a live `ArcHeader`.
        unsafe {
            if ((*ptr).flags & ARC_FLAG_IMMORTAL) != 0 || (*ptr).rc == 0 {
                return;
            }
            (*ptr).rc -= 1;
            if (*ptr).rc == 0 {
                self.drop_object(ptr);
            }
        }
    }

    /// Cold drop path called when `rc` reaches 0 (from Rust or C `OP_RELEASE`).
    /// Uses an explicit iterative worklist to release child ARC handles without stack overflow.
    ///
    /// # Safety
    /// `ptr` must point to a live `ArcHeader` in this heap whose `rc` has reached `0`.
    #[cold]
    #[inline(never)]
    pub unsafe fn drop_object(&mut self, ptr: *mut ArcHeader) {
        self.drop_worklist.push(ptr);
        while let Some(cur) = self.drop_worklist.pop() {
            // SAFETY: `cur` is a live `ArcHeader` with `rc == 0`.
            unsafe {
                self.unlink(cur);
                let wk = (*cur).weak_key;
                if wk != 0
                    && let Some(key) = HandleKey::from_raw(wk)
                {
                    let _ = self.weak_slots.remove(key);
                }
                if ((*cur).flags & ARC_FLAG_HAS_RC_FIELDS) != 0 {
                    let desc = self
                        .drop_descs
                        .get(usize::from((*cur).drop_desc_idx))
                        .copied()
                        .unwrap_or(DropDesc::POD);
                    if !desc.is_pod() {
                        self.release_children(cur, desc);
                    }
                }
                let freed = free_arc_object(cur);
                self.allocated_bytes = self.allocated_bytes.saturating_sub(freed);
            }
        }
    }

    unsafe fn release_children(&mut self, cur: *mut ArcHeader, desc: DropDesc) {
        let mut push_child = |raw: u64| {
            if raw == 0 {
                return;
            }
            let child = raw as usize as *mut ArcHeader;
            // SAFETY: `child` is a live ARC handle stored in `cur`.
            unsafe {
                if ((*child).flags & ARC_FLAG_IMMORTAL) == 0 && (*child).rc > 0 {
                    (*child).rc -= 1;
                    if (*child).rc == 0 {
                        self.drop_worklist.push(child);
                    }
                }
            }
        };
        let mut release_slots = |base: *const u64, slots: usize| {
            // SAFETY: `base` points to `slots` valid `u64` words (possibly unaligned for ArcBytes).
            unsafe {
                let mut m = desc.arc_mask;
                while m != 0 {
                    let s = m.trailing_zeros() as usize;
                    m &= m - 1;
                    if s < slots {
                        push_child(ptr::read_unaligned(base.add(s)));
                    }
                }
                let mut sm = desc.str_mask;
                while sm != 0 {
                    let s = sm.trailing_zeros() as usize;
                    sm &= sm - 1;
                    if s + 1 < slots {
                        let lo = ptr::read_unaligned(base.add(s));
                        let hi = ptr::read_unaligned(base.add(s + 1));
                        if let Some(p) = LunaStr::from_slots(&[lo, hi]).heap_ptr() {
                            push_child(p as usize as u64);
                        }
                    }
                }
            }
        };
        // SAFETY: `cur` is a live object of `(*cur).kind`.
        unsafe {
            match (*cur).kind {
                ARC_KIND_ARRAY => {
                    let arr = cur.cast::<ArcArray>();
                    if !(*arr).data.is_null() {
                        let w = (*arr).elem_width as usize;
                        for i in 0..((*arr).len as usize) {
                            release_slots((*arr).data.add(i * w), w);
                        }
                    }
                }
                ARC_KIND_MAP => {
                    let map = cur.cast::<ArcMap>();
                    if !(*map).ctrl.is_null() {
                        let cap = ((*map).cap_mask + 1) as usize;
                        let stride = (*map).entry_stride as usize;
                        for i in 0..cap {
                            if *(*map).ctrl.add(i) >= 0x80 {
                                release_slots((*map).entries.add(i * stride), stride);
                            }
                        }
                    }
                }
                _ => {
                    let obj = cur.cast::<ArcBytes>();
                    let slots = (*obj).byte_len / std::mem::size_of::<u64>();
                    let base = cur.cast::<u8>().add(std::mem::size_of::<ArcBytes>()).cast::<u64>();
                    release_slots(base, slots);
                }
            }
        }
    }

    /// Creates or retrieves the [`HandleKey`] weak reference for a live object.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn make_weak(&mut self, ptr: *mut ArcHeader) -> Option<HandleKey> {
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` is a live `ArcHeader`.
        unsafe {
            if (*ptr).weak_key != 0 {
                return HandleKey::from_raw((*ptr).weak_key);
            }
            let key = self.weak_slots.insert(ptr);
            (*ptr).weak_key = key.raw();
            (*ptr).flags |= ARC_FLAG_HAS_WEAK;
            Some(key)
        }
    }

    /// Upgrades a raw 64-bit weak handle (`0` = nil). If the target object is still alive,
    /// synchronously increments its reference count and returns its pointer.
    pub fn upgrade_weak(&mut self, raw_key: u64) -> Option<*mut ArcHeader> {
        let key = HandleKey::from_raw(raw_key)?;
        let ptr = *self.weak_slots.upgrade(key)?;
        self.rc_inc(ptr);
        Some(ptr)
    }
}

unsafe fn free_arc_object(ptr: *mut ArcHeader) -> usize {
    let mut freed = 0usize;
    // SAFETY: `ptr` was allocated by `ArcHeap` and has been unlinked.
    unsafe {
        match (*ptr).kind {
            ARC_KIND_ARRAY => {
                let arr = ptr.cast::<ArcArray>();
                if !(*arr).data.is_null() && ((*arr).header.flags & ARC_FLAG_INLINE_DATA) == 0 {
                    let slots = ((*arr).cap as usize).saturating_mul((*arr).elem_width as usize);
                    if slots > 0
                        && let Ok(layout) = Layout::array::<u64>(slots)
                    {
                        freed += layout.size();
                        dealloc((*arr).data.cast::<u8>(), layout);
                    }
                }
                let obj_layout = Layout::new::<ArcArray>();
                freed += obj_layout.size();
                dealloc(ptr.cast::<u8>(), obj_layout);
            }
            ARC_KIND_MAP => {
                let map = ptr.cast::<ArcMap>();
                if !(*map).ctrl.is_null() {
                    let cap = (u64::from((*map).cap_mask) + 1) as usize;
                    let stride = (*map).entry_stride as usize;
                    if let Ok(ctrl_layout) = Layout::array::<u8>(cap) {
                        freed += ctrl_layout.size();
                        dealloc((*map).ctrl, ctrl_layout);
                    }
                    if let Some(slots) = cap.checked_mul(stride)
                        && let Ok(entries_layout) = Layout::array::<u64>(slots)
                    {
                        freed += entries_layout.size();
                        dealloc((*map).entries.cast::<u8>(), entries_layout);
                    }
                }
                let obj_layout = Layout::new::<ArcMap>();
                freed += obj_layout.size();
                dealloc(ptr.cast::<u8>(), obj_layout);
            }
            _ => {
                let obj = ptr.cast::<ArcBytes>();
                let total = std::mem::size_of::<ArcBytes>() + (*obj).byte_len;
                freed += total;
                let layout = Layout::from_size_align_unchecked(total, 16);
                dealloc(ptr.cast::<u8>(), layout);
            }
        }
    }
    freed
}

impl Default for ArcHeap {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ArcHeap {
    fn drop(&mut self) {
        self.clear();
    }
}

/// 16-byte Lunaria string value with 14-byte Small String Optimization (SSO).
///
/// Layout:
/// - Inline (`raw[15] <= 14`): `raw[0..len]` holds UTF-8 bytes, `raw[15]` is `len`.
/// - Heap (`raw[15] == 0xFF`): `raw[0..8]` holds `*mut ArcHeader` (LE), `raw[8..12]` holds `len: u32` (LE).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LunaStr {
    raw: [u8; 16],
}

const _: () = assert!(std::mem::size_of::<LunaStr>() == 16);

impl LunaStr {
    /// Creates a `LunaStr` from a Rust `&str`, storing inline if `<= 14` bytes
    /// or allocating on `heap` otherwise. Returns `None` on heap OOM.
    pub fn try_from_str(s: &str, heap: &mut ArcHeap) -> Option<Self> {
        let bytes = s.as_bytes();
        let mut raw = [0_u8; 16];
        if bytes.len() <= SSO_MAX_LEN {
            raw[..bytes.len()].copy_from_slice(bytes);
            raw[15] = bytes.len() as u8;
        } else {
            let ptr = heap.try_alloc_bytes_raw(bytes.len(), false, ARC_KIND_STRING)?;
            // SAFETY: `ptr` was just allocated with `bytes.len()` payload bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    ptr.cast::<u8>().add(std::mem::size_of::<ArcBytes>()),
                    bytes.len(),
                );
            }
            raw[0..8].copy_from_slice(&(ptr as usize as u64).to_le_bytes());
            raw[8..12].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            raw[15] = HEAP_STR_TAG;
        }
        Some(Self {
            raw,
        })
    }

    /// Creates a `LunaStr` from a Rust `&str`, storing inline if `<= 14` bytes
    /// or allocating on `heap` otherwise.
    pub fn from_str(s: &str, heap: &mut ArcHeap) -> Self {
        Self::try_from_str(s, heap).expect("ARC heap OOM")
    }

    /// Constructs a `LunaStr` from two 64-bit VM register slots.
    pub fn from_slots(slots: &[u64; 2]) -> Self {
        let mut raw = [0; 16];
        raw[..8].copy_from_slice(&slots[0].to_le_bytes());
        raw[8..].copy_from_slice(&slots[1].to_le_bytes());
        Self {
            raw,
        }
    }

    /// Converts this `LunaStr` into two 64-bit VM register slots.
    pub fn slots(self) -> [u64; 2] {
        [
            u64::from_le_bytes(self.raw[..8].try_into().unwrap()),
            u64::from_le_bytes(self.raw[8..].try_into().unwrap()),
        ]
    }

    pub const fn is_inline(&self) -> bool {
        self.raw[15] <= SSO_MAX_LEN as u8
    }

    pub const fn is_heap(&self) -> bool {
        self.raw[15] == HEAP_STR_TAG
    }

    pub fn len(&self) -> usize {
        if self.is_inline() {
            self.raw[15] as usize
        } else {
            u32::from_le_bytes(self.raw[8..12].try_into().expect("4 bytes")) as usize
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the heap object pointer if this is a heap-allocated string.
    pub fn heap_ptr(&self) -> Option<*mut ArcHeader> {
        self.is_heap().then(|| {
            let addr = u64::from_le_bytes(self.raw[0..8].try_into().expect("8 bytes"));
            addr as usize as *mut ArcHeader
        })
    }

    /// Borrows the UTF-8 string contents.
    pub fn as_str<'a>(&'a self, heap: &'a ArcHeap) -> Option<&'a str> {
        let bytes = if self.is_inline() {
            &self.raw[..self.raw[15] as usize]
        } else {
            heap.payload(self.heap_ptr()?)?
        };
        str::from_utf8(bytes).ok()
    }

    /// Retains a heap string by incrementing its reference count. No-op for SSO strings.
    pub fn retain(&self, heap: &mut ArcHeap) {
        if let Some(ptr) = self.heap_ptr() {
            heap.rc_inc(ptr);
        }
    }

    /// Releases a heap string by decrementing its reference count. No-op for SSO strings.
    pub fn release(self, heap: &mut ArcHeap) {
        if let Some(ptr) = self.heap_ptr() {
            heap.rc_dec(ptr);
        }
    }
}
