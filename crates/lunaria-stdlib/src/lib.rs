//! Standard library for Lunaria (`std.math`, `std.io`, `std.fs` via `vfs`, and `runtime`).
//!
//! See `SPECIFICATION.md` §7.

macro_rules! impl_display_error {
    ($ty:ty, $this:ident => $($arm:pat => $fmt_args:expr),* $(,)?) => {
        impl std::fmt::Display for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self {
                    $($arm => $fmt_args(f),)*
                }
            }
        }
        impl std::error::Error for $ty {}
    };
}

macro_rules! impl_methods {
    () => {};
    ($(#[$attr:meta])* $vis:vis const fn $name:ident($($arg:tt)*) $(-> $ret:ty)? $body:block $($rest:tt)*) => {
        $(#[$attr])*
        $vis const fn $name($($arg)*) $(-> $ret)? $body
        impl_methods! { $($rest)* }
    };
    ($(#[$attr:meta])* $vis:vis fn $name:ident($($arg:tt)*) $(-> $ret:ty)? $body:block $($rest:tt)*) => {
        $(#[$attr])*
        $vis fn $name($($arg)*) $(-> $ret)? $body
        impl_methods! { $($rest)* }
    };
}

pub mod host;
pub mod math;
pub mod runtime;
pub mod vfs;

pub use host::{register_fs, register_stdlib, register_stdlib_with_writer};
pub use vfs::{LocalFsVfs, MemoryVfs, VfsBackend, VfsError};
