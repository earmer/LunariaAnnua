//! `std.data` — trait-abstracted zero-copy `DataBackend`, `roll_cold_cluster`,
//! and `Delta<T>` / `Timeline<T>` undo-redo & time-travel snapshots.

use bytemuck::{NoUninit, Pod};
use lunaria_handles::FrameArena;
use serde::{Deserialize, Serialize};
use std::alloc::Layout;
use std::collections::HashMap;
use std::fmt;
use std::ptr;
use std::slice;

/// Errors returned by [`DataBackend`] queries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataError {
    NotFound(String),
    InvalidRowSize {
        element_size: usize,
        actual_bytes: usize,
    },
    ArenaOutOfMemory,
    Backend(String),
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(table) => write!(f, "data table not found: {table}"),
            Self::InvalidRowSize {
                element_size,
                actual_bytes,
            } => write!(
                f,
                "table payload ({actual_bytes} bytes) is not a multiple of row size ({element_size})"
            ),
            Self::ArenaOutOfMemory => write!(f, "FrameArena capacity exhausted"),
            Self::Backend(msg) => write!(f, "data backend error: {msg}"),
        }
    }
}

impl std::error::Error for DataError {}

/// Trait-abstracted query backend supporting zero-copy typed slice reads into [`FrameArena`].
pub trait DataBackend {
    fn query_raw(&self, table: &str) -> Result<Vec<u8>, DataError>;

    /// Queries `table` and writes the rows directly into `arena` as a contiguous `&'a [T]`.
    fn query_into_arena<'a, T: Pod>(
        &self,
        table: &str,
        arena: &'a FrameArena,
    ) -> Result<&'a [T], DataError> {
        let raw = self.query_raw(table)?;
        let elem_size = core::mem::size_of::<T>();
        if elem_size == 0 || raw.len() % elem_size != 0 {
            return Err(DataError::InvalidRowSize {
                element_size: elem_size,
                actual_bytes: raw.len(),
            });
        }
        let count = raw.len() / elem_size;
        if count == 0 {
            return Ok(&[]);
        }
        let layout = Layout::array::<T>(count).map_err(|_| DataError::ArenaOutOfMemory)?;
        let dst = arena.alloc_layout(layout).ok_or(DataError::ArenaOutOfMemory)?;
        // SAFETY: `dst` is allocated from `arena` with exact size `raw.len()` and alignment
        // `align_of::<T>()`, does not overlap `raw`, and `T: Pod` permits any initialized bytes.
        unsafe {
            ptr::copy_nonoverlapping(raw.as_ptr(), dst.as_ptr(), raw.len());
            Ok(slice::from_raw_parts(dst.as_ptr().cast::<T>(), count))
        }
    }
}

/// In-memory [`DataBackend`] for testing and host-side mock tables.
#[derive(Clone, Debug, Default)]
pub struct MemoryDataBackend {
    tables: HashMap<String, Vec<u8>>,
}

impl MemoryDataBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert_slice<T: NoUninit>(&mut self, table: impl Into<String>, rows: &[T]) {
        self.tables.insert(table.into(), bytemuck::cast_slice(rows).to_vec());
    }

    pub fn insert_raw(&mut self, table: impl Into<String>, bytes: Vec<u8>) {
        self.tables.insert(table.into(), bytes);
    }
}

impl DataBackend for MemoryDataBackend {
    fn query_raw(&self, table: &str) -> Result<Vec<u8>, DataError> {
        self.tables.get(table).cloned().ok_or_else(|| DataError::NotFound(table.to_owned()))
    }
}

/// Candidate record for [`roll_cold_cluster`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColdItem {
    pub id: u64,
    pub age_days: f32,
    pub weight: f32,
}

/// Deterministic half-life cold-cluster sampler (`db.roll_cold_cluster(seed, decay_days)`).
///
/// Surfaces neglected/cold items using a deterministic SplitMix64 PRNG seeded by `seed`,
/// weighting each item by `weight * (1 - 0.5^(age_days / decay_days))` so older items
/// reliably surface for archiving, compaction, or creative collision.
pub fn roll_cold_cluster(items: &[ColdItem], seed: u64, decay_days: f32, count: usize) -> Vec<u64> {
    if items.is_empty() || count == 0 {
        return Vec::new();
    }
    let half_life = decay_days.max(1e-3);
    let mut pool: Vec<(u64, f64)> = items
        .iter()
        .map(|item| {
            let coldness = 1.0_f64 - 0.5_f64.powf(f64::from(item.age_days.max(0.0) / half_life));
            let score = (f64::from(item.weight.max(0.0)) * coldness).max(1e-6);
            (item.id, score)
        })
        .collect();

    let mut state = seed;
    let pick_count = count.min(pool.len());
    let mut selected = Vec::with_capacity(pick_count);

    for _ in 0..pick_count {
        let total: f64 = pool.iter().map(|(_, w)| *w).sum();
        let r = splitmix64_f64(&mut state) * total;
        let mut acc = 0.0;
        let mut chosen_idx = pool.len() - 1;
        for (idx, &(_, w)) in pool.iter().enumerate() {
            acc += w;
            if r <= acc {
                chosen_idx = idx;
                break;
            }
        }
        selected.push(pool.remove(chosen_idx).0);
    }

    selected
}

fn splitmix64_f64(state: &mut u64) -> f64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    // Map upper 53 bits uniformly into [0.0, 1.0).
    ((z >> 11) as f64) * (1.0 / ((1_u64 << 53) as f64))
}

/// Reversible state transition recorded in a [`Timeline`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delta<T> {
    pub before: T,
    pub after: T,
    pub label: String,
    pub timestamp: u64,
}

impl<T: Clone> Delta<T> {
    pub fn new(before: T, after: T, label: impl Into<String>, timestamp: u64) -> Self {
        Self {
            before,
            after,
            label: label.into(),
            timestamp,
        }
    }

    pub fn invert(&self) -> Self {
        Self {
            before: self.after.clone(),
            after: self.before.clone(),
            label: format!("undo: {}", self.label),
            timestamp: self.timestamp,
        }
    }
}

/// Undo/redo and time-travel state snapshot timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Timeline<T> {
    current: T,
    past: Vec<Delta<T>>,
    future: Vec<Delta<T>>,
}

impl<T: Clone> Timeline<T> {
    pub fn new(initial: T) -> Self {
        Self {
            current: initial,
            past: Vec::new(),
            future: Vec::new(),
        }
    }

    pub fn current(&self) -> &T {
        &self.current
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    pub fn past(&self) -> &[Delta<T>] {
        &self.past
    }

    pub fn future(&self) -> &[Delta<T>] {
        &self.future
    }

    /// Commits a new state, clearing any redo branch.
    pub fn commit(&mut self, next: T, label: impl Into<String>, timestamp: u64) {
        let delta = Delta::new(self.current.clone(), next.clone(), label, timestamp);
        self.past.push(delta);
        self.future.clear();
        self.current = next;
    }

    /// Steps backward one delta, returning the restored state.
    pub fn undo(&mut self) -> Option<&T> {
        let delta = self.past.pop()?;
        self.current = delta.before.clone();
        self.future.push(delta);
        Some(&self.current)
    }

    /// Steps forward one delta, returning the re-applied state.
    pub fn redo(&mut self) -> Option<&T> {
        let delta = self.future.pop()?;
        self.current = delta.after.clone();
        self.past.push(delta);
        Some(&self.current)
    }

    /// Reconstructs the state at historical step `0..=past.len()` without mutating the timeline.
    pub fn snapshot_at(&self, step: usize) -> Option<T> {
        if step > self.past.len() {
            return None;
        }
        if step == self.past.len() {
            return Some(self.current.clone());
        }
        Some(self.past[step].before.clone())
    }
}
