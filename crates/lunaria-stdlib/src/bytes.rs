//! `std.bytes` — safe zero-copy `bytemuck`-backed struct and slice casting.

use bytemuck::{NoUninit, Pod, PodCastError};
use std::fmt;

/// Errors returned by [`cast_struct`], [`cast_struct_mut`], [`cast_struct_copy`], and [`cast_slice`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BytesError {
    SizeMismatch {
        expected: usize,
        actual: usize,
    },
    AlignmentMismatch {
        required_align: usize,
    },
    InvalidSliceLength {
        element_size: usize,
        actual_bytes: usize,
    },
    ZeroSizedType,
}

impl fmt::Display for BytesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SizeMismatch {
                expected,
                actual,
            } => {
                write!(f, "byte slice size mismatch: expected {expected} bytes, got {actual}")
            }
            Self::AlignmentMismatch {
                required_align,
            } => {
                write!(f, "byte slice is not aligned to {required_align} bytes")
            }
            Self::InvalidSliceLength {
                element_size,
                actual_bytes,
            } => {
                write!(
                    f,
                    "byte slice length ({actual_bytes}) is not a multiple of element size ({element_size})"
                )
            }
            Self::ZeroSizedType => write!(f, "cannot cast bytes into a zero-sized type"),
        }
    }
}

impl std::error::Error for BytesError {}

/// Zero-copy casts `bytes` into `&T`, verifying exact size and alignment.
pub fn cast_struct<T: Pod>(bytes: &[u8]) -> Result<&T, BytesError> {
    let expected = core::mem::size_of::<T>();
    if expected == 0 {
        return Err(BytesError::ZeroSizedType);
    }
    if bytes.len() != expected {
        return Err(BytesError::SizeMismatch {
            expected,
            actual: bytes.len(),
        });
    }
    bytemuck::try_from_bytes(bytes).map_err(|err| match err {
        PodCastError::TargetAlignmentGreaterAndInputNotAligned => BytesError::AlignmentMismatch {
            required_align: core::mem::align_of::<T>(),
        },
        _ => BytesError::SizeMismatch {
            expected,
            actual: bytes.len(),
        },
    })
}

/// Zero-copy casts `bytes` into `&mut T`, verifying exact size and alignment.
pub fn cast_struct_mut<T: Pod>(bytes: &mut [u8]) -> Result<&mut T, BytesError> {
    let expected = core::mem::size_of::<T>();
    if expected == 0 {
        return Err(BytesError::ZeroSizedType);
    }
    let actual = bytes.len();
    if actual != expected {
        return Err(BytesError::SizeMismatch {
            expected,
            actual,
        });
    }
    bytemuck::try_from_bytes_mut(bytes).map_err(|err| match err {
        PodCastError::TargetAlignmentGreaterAndInputNotAligned => BytesError::AlignmentMismatch {
            required_align: core::mem::align_of::<T>(),
        },
        _ => BytesError::SizeMismatch {
            expected,
            actual,
        },
    })
}

/// Reads a `T` by value from `bytes` without requiring alignment, verifying exact size.
pub fn cast_struct_copy<T: Pod>(bytes: &[u8]) -> Result<T, BytesError> {
    let expected = core::mem::size_of::<T>();
    if expected == 0 {
        return Err(BytesError::ZeroSizedType);
    }
    if bytes.len() != expected {
        return Err(BytesError::SizeMismatch {
            expected,
            actual: bytes.len(),
        });
    }
    Ok(bytemuck::pod_read_unaligned(bytes))
}

/// Zero-copy casts `bytes` into `&[T]`, verifying alignment and exact multiple of `size_of::<T>()`.
pub fn cast_slice<T: Pod>(bytes: &[u8]) -> Result<&[T], BytesError> {
    let elem = core::mem::size_of::<T>();
    if elem == 0 {
        return Err(BytesError::ZeroSizedType);
    }
    if bytes.len() % elem != 0 {
        return Err(BytesError::InvalidSliceLength {
            element_size: elem,
            actual_bytes: bytes.len(),
        });
    }
    bytemuck::try_cast_slice(bytes).map_err(|err| match err {
        PodCastError::TargetAlignmentGreaterAndInputNotAligned => BytesError::AlignmentMismatch {
            required_align: core::mem::align_of::<T>(),
        },
        _ => BytesError::InvalidSliceLength {
            element_size: elem,
            actual_bytes: bytes.len(),
        },
    })
}

/// Views a `NoUninit` value as a raw byte slice with zero copies.
pub fn as_bytes<T: NoUninit>(value: &T) -> &[u8] {
    bytemuck::bytes_of(value)
}

/// Views a slice of `NoUninit` values as a raw byte slice with zero copies.
pub fn slice_as_bytes<T: NoUninit>(slice: &[T]) -> &[u8] {
    bytemuck::cast_slice(slice)
}
