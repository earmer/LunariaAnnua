//! `StructLayoutSchema` with explicit zeroed padding (`_padN`) for `bytemuck::Pod` safety.
//!
//! See `SPECIFICATION.md` §6.1.

use bytemuck::{Pod, Zeroable};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Specification for a single logical field in a `#[repr(C)]` struct.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSpec {
    pub name: String,
    pub size: usize,
    pub align: usize,
}

impl FieldSpec {
    pub fn new(name: impl Into<String>, size: usize, align: usize) -> Self {
        Self {
            name: name.into(),
            size,
            align,
        }
    }
}

/// Concrete laid-out field inside a [`StructLayoutSchema`], including explicit `_padN` fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldLayout {
    pub name: String,
    pub offset: usize,
    pub size: usize,
    pub align: usize,
    pub is_padding: bool,
}

/// Errors returned when constructing or validating a [`StructLayoutSchema`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaError {
    InvalidAlignment {
        field: String,
        align: usize,
    },
    SizeOverflow {
        field: String,
    },
    BufferSizeMismatch {
        expected: usize,
        actual: usize,
    },
    NonZeroPadding {
        field: String,
        offset: usize,
        size: usize,
    },
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAlignment {
                field,
                align,
            } => {
                write!(f, "field `{field}` has invalid non-power-of-two alignment {align}")
            }
            Self::SizeOverflow {
                field,
            } => {
                write!(f, "struct layout overflow while placing field `{field}`")
            }
            Self::BufferSizeMismatch {
                expected,
                actual,
            } => {
                write!(f, "buffer length {actual} does not match schema size {expected}")
            }
            Self::NonZeroPadding {
                field,
                offset,
                size,
            } => write!(
                f,
                "padding field `{field}` at offset {offset} ({size}B) contains non-zero bytes"
            ),
        }
    }
}

impl std::error::Error for SchemaError {}

/// A C-ABI struct layout where every alignment hole and trailing padding gap is materialized
/// as an explicit zeroed `_padN: [u8; K]` field, satisfying `bytemuck::Pod` (`NoUninit`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructLayoutSchema {
    pub name: String,
    pub fields: Vec<FieldLayout>,
    pub size: usize,
    pub align: usize,
}

impl StructLayoutSchema {
    /// Computes a `#[repr(C)]` layout from logical `specs`, inserting explicit `_padN` fields
    /// for all internal alignment holes and trailing struct padding.
    pub fn build(name: impl Into<String>, specs: &[FieldSpec]) -> Result<Self, SchemaError> {
        let mut fields = Vec::with_capacity(specs.len());
        let mut offset = 0usize;
        let mut max_align = 1usize;
        let mut pad_idx = 0usize;

        for spec in specs {
            if !spec.align.is_power_of_two() {
                return Err(SchemaError::InvalidAlignment {
                    field: spec.name.clone(),
                    align: spec.align,
                });
            }
            max_align = max_align.max(spec.align);

            let aligned = align_up(offset, spec.align, &spec.name)?;
            if aligned > offset {
                fields.push(field(format!("_pad{pad_idx}"), offset, aligned - offset, 1, true));
                pad_idx += 1;
            }
            offset = aligned.checked_add(spec.size).ok_or_else(|| overflow(&spec.name))?;
            fields.push(field(spec.name.clone(), aligned, spec.size, spec.align, false));
        }

        let total_size = align_up(offset, max_align, "<trailing_padding>")?;
        if total_size > offset {
            fields.push(field(format!("_pad{pad_idx}"), offset, total_size - offset, 1, true));
        }

        Ok(Self {
            name: name.into(),
            fields,
            size: total_size,
            align: max_align,
        })
    }

    /// Returns an iterator over non-padding logical fields.
    pub fn logical_fields(&self) -> impl Iterator<Item = &FieldLayout> {
        self.fields.iter().filter(|f| !f.is_padding)
    }

    /// Returns an iterator over explicit `_padN` padding fields.
    pub fn padding_fields(&self) -> impl Iterator<Item = &FieldLayout> {
        self.fields.iter().filter(|f| f.is_padding)
    }

    /// Returns `true` if every byte in `0..self.size` is covered by either a logical field
    /// or an explicit `_padN` field with no gaps or overlaps.
    pub fn has_zero_implicit_padding(&self) -> bool {
        let end =
            self.fields.iter().try_fold(0usize, |cur, f| (f.offset == cur).then_some(cur + f.size));
        end == Some(self.size)
    }

    /// Allocates a zeroed byte buffer matching `self.size`.
    pub fn zeroed_buffer(&self) -> Vec<u8> {
        vec![0u8; self.size]
    }

    /// Zeroes all explicit `_padN` regions in `buf` so the buffer is safe for `NoUninit` transfer.
    pub fn zero_padding_bytes(&self, buf: &mut [u8]) -> Result<(), SchemaError> {
        self.check_len(buf.len())?;
        for pad in self.padding_fields() {
            buf[pad.offset..pad.offset + pad.size].fill(0);
        }
        Ok(())
    }

    /// Verifies that `buf` has exact length `self.size` and that all `_padN` bytes are zero.
    pub fn validate_zeroed_padding(&self, buf: &[u8]) -> Result<(), SchemaError> {
        self.check_len(buf.len())?;
        for pad in self.padding_fields() {
            if buf[pad.offset..pad.offset + pad.size].iter().any(|&b| b != 0) {
                return Err(SchemaError::NonZeroPadding {
                    field: pad.name.clone(),
                    offset: pad.offset,
                    size: pad.size,
                });
            }
        }
        Ok(())
    }

    /// Checks that a Rust `bytemuck::Pod` type `T` matches this schema's size and alignment.
    pub fn matches_pod_type<T: Pod + Zeroable>(&self) -> bool {
        core::mem::size_of::<T>() == self.size && core::mem::align_of::<T>() == self.align
    }

    fn check_len(&self, actual: usize) -> Result<(), SchemaError> {
        (actual == self.size).then_some(()).ok_or(SchemaError::BufferSizeMismatch {
            expected: self.size,
            actual,
        })
    }
}

fn overflow(field: &str) -> SchemaError {
    SchemaError::SizeOverflow {
        field: field.to_owned(),
    }
}

fn field(name: String, offset: usize, size: usize, align: usize, is_padding: bool) -> FieldLayout {
    FieldLayout {
        name,
        offset,
        size,
        align,
        is_padding,
    }
}

fn align_up(offset: usize, align: usize, field: &str) -> Result<usize, SchemaError> {
    offset.checked_add((align - offset % align) % align).ok_or_else(|| overflow(field))
}
