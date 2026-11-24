//! `std.bytes` — safe zero-copy `bytemuck`-backed struct and slice casting.

use bytemuck::{NoUninit, Pod, PodCastError};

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

impl_display_error!(BytesError, self =>
    Self::SizeMismatch { expected, actual } => |f: &mut std::fmt::Formatter<'_>| {
        write!(f, "byte slice size mismatch: expected {expected} bytes, got {actual}")
    },
    Self::AlignmentMismatch { required_align } => |f: &mut std::fmt::Formatter<'_>| {
        write!(f, "byte slice is not aligned to {required_align} bytes")
    },
    Self::InvalidSliceLength { element_size, actual_bytes } => |f: &mut std::fmt::Formatter<'_>| {
        write!(f, "byte slice length ({actual_bytes}) is not a multiple of element size ({element_size})")
    },
    Self::ZeroSizedType => |f: &mut std::fmt::Formatter<'_>| {
        write!(f, "cannot cast bytes into a zero-sized type")
    },
);

fn non_zero_size<T>() -> Result<usize, BytesError> {
    let size = core::mem::size_of::<T>();
    if size == 0 {
        Err(BytesError::ZeroSizedType)
    } else {
        Ok(size)
    }
}

fn check_struct_len<T>(actual: usize) -> Result<usize, BytesError> {
    let expected = non_zero_size::<T>()?;
    if actual != expected {
        Err(BytesError::SizeMismatch {
            expected,
            actual,
        })
    } else {
        Ok(expected)
    }
}

fn map_cast_err<T>(err: PodCastError, fallback: BytesError) -> BytesError {
    match err {
        PodCastError::TargetAlignmentGreaterAndInputNotAligned => BytesError::AlignmentMismatch {
            required_align: core::mem::align_of::<T>(),
        },
        _ => fallback,
    }
}

macro_rules! impl_cast_struct {
    ($doc:literal, $fn:ident, $bytes_ty:ty, $ret_ty:ty, $bytemuck_fn:path) => {
        #[doc = $doc]
        pub fn $fn<T: Pod>(bytes: $bytes_ty) -> Result<$ret_ty, BytesError> {
            let actual = bytes.len();
            let expected = check_struct_len::<T>(actual)?;
            $bytemuck_fn(bytes).map_err(|e| {
                map_cast_err::<T>(
                    e,
                    BytesError::SizeMismatch {
                        expected,
                        actual,
                    },
                )
            })
        }
    };
}

impl_cast_struct!(
    "Zero-copy casts `bytes` into `&T`, verifying exact size and alignment.",
    cast_struct,
    &[u8],
    &T,
    bytemuck::try_from_bytes
);
impl_cast_struct!(
    "Zero-copy casts `bytes` into `&mut T`, verifying exact size and alignment.",
    cast_struct_mut,
    &mut [u8],
    &mut T,
    bytemuck::try_from_bytes_mut
);

/// Reads a `T` by value from `bytes` without requiring alignment, verifying exact size.
pub fn cast_struct_copy<T: Pod>(bytes: &[u8]) -> Result<T, BytesError> {
    check_struct_len::<T>(bytes.len())?;
    Ok(bytemuck::pod_read_unaligned(bytes))
}

/// Zero-copy casts `bytes` into `&[T]`, verifying alignment and exact multiple of `size_of::<T>()`.
pub fn cast_slice<T: Pod>(bytes: &[u8]) -> Result<&[T], BytesError> {
    let (element_size, actual_bytes) = (non_zero_size::<T>()?, bytes.len());
    if actual_bytes % element_size != 0 {
        return Err(BytesError::InvalidSliceLength {
            element_size,
            actual_bytes,
        });
    }
    bytemuck::try_cast_slice(bytes).map_err(|e| {
        map_cast_err::<T>(
            e,
            BytesError::InvalidSliceLength {
                element_size,
                actual_bytes,
            },
        )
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
