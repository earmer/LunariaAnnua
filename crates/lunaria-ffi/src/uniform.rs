//! Makepad-style GPU uniform slot packing (`TightC`, `Metal`, `Std140`).
//!
//! See `SPECIFICATION.md` §6.2.

use crate::schema::StructLayoutSchema;
use serde::{Deserialize, Serialize};

/// Uniform buffer alignment & packing rule for CPU/GPU shader interop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PackingRule {
    /// Tightly packed 4-byte float slots (alignment = 1 float).
    TightC,
    /// Apple Metal shading language rules (`vec3` occupies 4 float slots / 16-byte aligned).
    Metal,
    /// OpenGL / Vulkan `std140` rules (`vec3` is 16-byte aligned, occupies 3 float slots).
    Std140,
}

/// Places a single uniform of `float_slots` 32-bit floats using `rule`, advancing `cursor`
/// and returning the starting float-slot offset.
pub fn place_uniform_slot(rule: PackingRule, cursor: &mut usize, float_slots: usize) -> usize {
    // In Metal, a 3-float vector (float3 / vec3) has size 16 bytes (4 float slots).
    let size = if matches!(rule, PackingRule::Metal) && float_slots == 3 {
        4
    } else {
        float_slots
    };
    let align = match rule {
        PackingRule::TightC => 1,
        PackingRule::Std140 | PackingRule::Metal => match size {
            0 | 1 => 1,
            2 => 2,
            _ => 4,
        },
    };
    let rem = *cursor % align;
    if rem != 0 {
        *cursor += align - rem;
    }
    let offset = *cursor;
    *cursor += size;
    offset
}

/// A placed uniform entry inside a [`UniformPacking`] layout.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniformSlot {
    pub name: String,
    pub float_offset: usize,
    pub float_slots: usize,
    pub byte_offset: usize,
    pub byte_size: usize,
}

/// Accumulates GPU uniform slots according to a [`PackingRule`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UniformPacking {
    rule: PackingRule,
    cursor: usize,
    slots: Vec<UniformSlot>,
}

impl UniformPacking {
    pub fn new(rule: PackingRule) -> Self {
        Self {
            rule,
            cursor: 0,
            slots: Vec::new(),
        }
    }

    pub fn rule(&self) -> PackingRule {
        self.rule
    }

    /// Places a uniform field of `float_slots` 32-bit floats and returns its slot descriptor.
    pub fn place(&mut self, name: impl Into<String>, float_slots: usize) -> &UniformSlot {
        let float_offset = place_uniform_slot(self.rule, &mut self.cursor, float_slots);
        let byte_size = float_slots * core::mem::size_of::<f32>();
        let slot = UniformSlot {
            name: name.into(),
            float_offset,
            float_slots,
            byte_offset: float_offset * core::mem::size_of::<f32>(),
            byte_size,
        };
        self.slots.push(slot);
        self.slots.last().expect("slot just pushed")
    }

    pub fn slots(&self) -> &[UniformSlot] {
        &self.slots
    }

    /// Total number of 32-bit float slots consumed so far.
    pub fn total_float_slots(&self) -> usize {
        self.cursor
    }

    /// Total size in bytes consumed so far.
    pub fn total_bytes(&self) -> usize {
        self.cursor * core::mem::size_of::<f32>()
    }

    /// Verifies that every logical field in `schema` has the exact same byte offset as the
    /// corresponding uniform slot in `self`.
    pub fn verify_matches_schema(&self, schema: &StructLayoutSchema) -> bool {
        let logical: Vec<_> = schema.logical_fields().collect();
        if logical.len() != self.slots.len() {
            return false;
        }
        logical
            .iter()
            .zip(self.slots.iter())
            .all(|(field, slot)| field.offset == slot.byte_offset && field.size == slot.byte_size)
    }
}
