//! Static type representation and memory-model classification for Lunaria.

use std::fmt;

/// Unique identifier for a module in a compiled [`crate::resolver::ModuleGraph`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct ModuleId(pub usize);

/// Unique identifier for a user-defined nominal type (struct, ref struct, arena struct, enum, interface).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct TypeDefId {
    pub module: ModuleId,
    pub index: usize,
}

/// Memory storage class for a `struct` declaration.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum StructKind {
    /// Pure value `struct` (`#[repr(C)]`, stack/register POD).
    Value,
    /// ARC heap-managed `ref struct`.
    Ref,
}

/// Static type in the Lunaria type system.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum Type {
    Unit,
    Bool,
    I64,
    F64,
    Str,
    Struct(TypeDefId),
    RefStruct(TypeDefId),
    Optional(Box<Type>),
    DynArray(Box<Type>),
    Map(Box<Type>, Box<Type>),
    /// Unresolved / error recovery sentinel.
    Error,
    /// Type variable / inferred placeholder (e.g. `nil` before unifying with `?T`).
    Unknown,
}

impl Type {
    /// Returns `true` if this type is an integer primitive.
    pub fn is_int(&self) -> bool {
        matches!(self, Self::I64)
    }

    /// Returns `true` if this type is a floating-point primitive.
    pub fn is_float(&self) -> bool {
        matches!(self, Self::F64)
    }

    /// Returns `true` if this type is numeric (int or float).
    pub fn is_numeric(&self) -> bool {
        self.is_int() || self.is_float()
    }

    /// Returns `true` if values of this type are managed by ARC on the heap.
    pub fn is_arc_managed(&self) -> bool {
        match self {
            Self::RefStruct(_) | Self::DynArray(_) | Self::Map(_, _) | Self::Str => true,
            Self::Optional(inner) => inner.is_arc_managed(),
            _ => false,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tag_fmt = |f: &mut fmt::Formatter<'_>, kind: &str, id: TypeDefId| {
            write!(f, "{kind}#{}:{}", id.module.0, id.index)
        };
        match self {
            Self::Unit => f.write_str("unit"),
            Self::Bool => f.write_str("bool"),
            Self::I64 => f.write_str("i64"),
            Self::F64 => f.write_str("f64"),
            Self::Str => f.write_str("str"),
            Self::Struct(id) => tag_fmt(f, "struct", *id),
            Self::RefStruct(id) => tag_fmt(f, "ref struct", *id),
            Self::Optional(inner) => write!(f, "?{inner}"),
            Self::DynArray(elem) => write!(f, "[..]{elem}"),
            Self::Map(k, v) => write!(f, "[{k}]{v}"),
            Self::Error => f.write_str("<error>"),
            Self::Unknown => f.write_str("<unknown>"),
        }
    }
}
