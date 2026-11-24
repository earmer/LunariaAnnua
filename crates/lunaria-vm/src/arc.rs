//! Non-atomic `u32` ARC heap, `SlotMap` weak references, and 14-byte SSO strings.

use std::{collections::HashMap, str};

use lunaria_handles::{HandleKey, SlotMap};

/// Maximum inline byte length for Small String Optimization (SSO).
pub const SSO_MAX_LEN: usize = 14;

const HEAP_STR_TAG: u8 = 0xFF;

/// Heap-allocated object managed by [`ArcHeap`] with a non-atomic `u32` reference count.
pub struct ArcObject {
    rc: u32,
    weak_key: Option<HandleKey>,
    payload: Vec<u8>,
}

impl ArcObject {
    pub fn ref_count(&self) -> u32 {
        self.rc
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    pub fn payload_mut(&mut self) -> &mut [u8] {
        &mut self.payload
    }
}

/// Non-atomic `u32` ARC heap integrated with [`SlotMap`] for weak references.
pub struct ArcHeap {
    live: HashMap<usize, Box<ArcObject>>,
    weak_slots: SlotMap<*mut ArcObject>,
}

impl ArcHeap {
    pub fn new() -> Self {
        Self {
            live: HashMap::new(),
            weak_slots: SlotMap::new(),
        }
    }

    /// Number of currently live heap objects.
    pub fn live_count(&self) -> usize {
        self.live.len()
    }

    /// Allocates a zero-initialized ARC object of `size` bytes with `rc = 1`.
    pub fn alloc_zeroed(&mut self, size: usize) -> *mut ArcObject {
        self.alloc_bytes(vec![0_u8; size])
    }

    /// Allocates an ARC object owning `payload` with `rc = 1`.
    pub fn alloc_bytes(&mut self, payload: Vec<u8>) -> *mut ArcObject {
        let mut obj = Box::new(ArcObject {
            rc: 1,
            weak_key: None,
            payload,
        });
        let ptr = std::ptr::from_mut(&mut *obj);
        self.live.insert(ptr as usize, obj);
        ptr
    }

    /// Returns whether `ptr` refers to a currently live object in this heap.
    pub fn is_live(&self, ptr: *const ArcObject) -> bool {
        !ptr.is_null() && self.live.contains_key(&(ptr as usize))
    }

    /// Borrows the payload of a live object, or `None` if not live.
    pub fn payload(&self, ptr: *const ArcObject) -> Option<&[u8]> {
        self.live.get(&(ptr as usize)).map(|obj| obj.payload())
    }

    /// Returns the current reference count of a live object, or `None` if not live.
    pub fn ref_count(&self, ptr: *const ArcObject) -> Option<u32> {
        self.live.get(&(ptr as usize)).map(|obj| obj.rc)
    }

    /// Increments the non-atomic `u32` reference count. No-op for null or non-live pointers.
    pub fn rc_inc(&mut self, ptr: *mut ArcObject) {
        if let Some(obj) = self.live.get_mut(&(ptr as usize)) {
            obj.rc = obj.rc.checked_add(1).expect("ARC refcount overflow");
        }
    }

    /// Decrements the reference count and immediately frees the object when `rc == 0`,
    /// invalidating any associated `SlotMap` weak handle.
    pub fn rc_dec(&mut self, ptr: *mut ArcObject) {
        let addr = ptr as usize;
        let should_free = match self.live.get_mut(&addr) {
            Some(obj) => {
                obj.rc -= 1;
                obj.rc == 0
            }
            None => false,
        };
        if should_free && let Some(obj) = self.live.remove(&addr) {
            if let Some(key) = obj.weak_key {
                let _ = self.weak_slots.remove(key);
            }
        }
    }

    /// Creates or retrieves the [`HandleKey`] weak reference for a live object.
    pub fn make_weak(&mut self, ptr: *mut ArcObject) -> Option<HandleKey> {
        let obj = self.live.get_mut(&(ptr as usize))?;
        if let Some(key) = obj.weak_key {
            return Some(key);
        }
        let key = self.weak_slots.insert(ptr);
        obj.weak_key = Some(key);
        Some(key)
    }

    /// Upgrades a raw 64-bit weak handle (`0` = nil). If the target object is still alive,
    /// synchronously increments its reference count and returns its pointer.
    pub fn upgrade_weak(&mut self, raw_key: u64) -> Option<*mut ArcObject> {
        let key = HandleKey::from_raw(raw_key)?;
        let ptr = *self.weak_slots.upgrade(key)?;
        self.rc_inc(ptr);
        Some(ptr)
    }
}

impl Default for ArcHeap {
    fn default() -> Self {
        Self::new()
    }
}

/// 16-byte Lunaria string value with 14-byte Small String Optimization (SSO).
///
/// Layout:
/// - Inline (`raw[15] <= 14`): `raw[0..len]` holds UTF-8 bytes, `raw[15]` is `len`.
/// - Heap (`raw[15] == 0xFF`): `raw[0..8]` holds `*mut ArcObject` (LE), `raw[8..12]` holds `len: u32` (LE).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LunaStr {
    raw: [u8; 16],
}

const _: () = assert!(std::mem::size_of::<LunaStr>() == 16);

impl LunaStr {
    /// Creates a `LunaStr` from a Rust `&str`, storing inline if `<= 14` bytes
    /// or allocating on `heap` otherwise.
    pub fn from_str(s: &str, heap: &mut ArcHeap) -> Self {
        let bytes = s.as_bytes();
        let mut raw = [0_u8; 16];
        if bytes.len() <= SSO_MAX_LEN {
            raw[..bytes.len()].copy_from_slice(bytes);
            raw[15] = bytes.len() as u8;
        } else {
            let ptr = heap.alloc_bytes(bytes.to_vec());
            raw[0..8].copy_from_slice(&(ptr as usize as u64).to_le_bytes());
            raw[8..12].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            raw[15] = HEAP_STR_TAG;
        }
        Self {
            raw,
        }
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
            u32::from_le_bytes([self.raw[8], self.raw[9], self.raw[10], self.raw[11]]) as usize
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the heap object pointer if this is a heap-allocated string.
    pub fn heap_ptr(&self) -> Option<*mut ArcObject> {
        if self.is_heap() {
            let addr = u64::from_le_bytes([
                self.raw[0],
                self.raw[1],
                self.raw[2],
                self.raw[3],
                self.raw[4],
                self.raw[5],
                self.raw[6],
                self.raw[7],
            ]);
            Some(addr as usize as *mut ArcObject)
        } else {
            None
        }
    }

    /// Borrows the UTF-8 string contents.
    ///
    /// For heap strings, `heap` must be the heap that owns the underlying [`ArcObject`].
    pub fn as_str<'a>(&'a self, heap: &'a ArcHeap) -> Option<&'a str> {
        if self.is_inline() {
            let len = self.raw[15] as usize;
            str::from_utf8(&self.raw[..len]).ok()
        } else {
            let ptr = self.heap_ptr()?;
            let bytes = heap.payload(ptr)?;
            str::from_utf8(bytes).ok()
        }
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
