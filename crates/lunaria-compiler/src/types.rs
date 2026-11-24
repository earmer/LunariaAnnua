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
    /// Frame-arena POD `arena struct` (or `@arena struct`).
    Arena,
}

/// Static type in the Lunaria type system.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum Type {
    Unit,
    Bool,
    U8,
    I32,
    I64,
    U64,
    F32,
    F64,
    Str,
    Rid,
    Struct(TypeDefId),
    RefStruct(TypeDefId),
    ArenaStruct(TypeDefId),
    Enum(TypeDefId),
    Interface(TypeDefId),
    Optional(Box<Type>),
    Result(Box<Type>),
    Weak(Box<Type>),
    Slice(Box<Type>),
    DynArray(Box<Type>),
    Map(Box<Type>, Box<Type>),
    Fn {
        params: Vec<Type>,
        ret: Box<Type>,
    },
    /// A module namespace value (e.g. `math_utils` in `math_utils.lerp_f32`).
    Module(ModuleId),
    /// Built-in opaque UI / stdlib node type.
    BuiltinNamed(String),
    /// Unresolved / error recovery sentinel.
    Error,
    /// Type variable / inferred placeholder (e.g. `nil` before unifying with `?T`).
    Unknown,
}

impl Type {
    /// Returns `true` if this type is an integer primitive.
    pub fn is_int(&self) -> bool {
        matches!(self, Self::U8 | Self::I32 | Self::I64 | Self::U64)
    }

    /// Returns `true` if this type is a floating-point primitive.
    pub fn is_float(&self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    /// Returns `true` if this type is numeric (int or float).
    pub fn is_numeric(&self) -> bool {
        self.is_int() || self.is_float()
    }

    /// Returns `true` if values of this type are managed by ARC on the heap.
    ///
    /// Per `SPECIFICATION.md`:
    /// - `ref struct`, `[..]T`, `[K]V`, `str`, and closures are ARC-managed.
    /// - Primitives, value `struct`, `arena struct`, `RID`, `weak ?T`, and `[]T` slices are not.
    pub fn is_arc_managed(&self) -> bool {
        match self {
            Self::RefStruct(_) | Self::DynArray(_) | Self::Map(_, _) | Self::Str => true,
            Self::Optional(inner) | Self::Result(inner) => inner.is_arc_managed(),
            _ => false,
        }
    }

    /// Returns `true` if this type is a FrameArena-allocated struct.
    pub fn is_arena_type(&self) -> bool {
        match self {
            Self::ArenaStruct(_) => true,
            Self::Optional(inner) | Self::Result(inner) | Self::Slice(inner) => {
                inner.is_arena_type()
            }
            _ => false,
        }
    }

    /// Returns `true` if this type is eligible for `FrameArena` POD allocation
    /// (must not be ARC-managed).
    pub fn is_arena_pod(&self) -> bool {
        !self.is_arc_managed()
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unit => write!(f, "unit"),
            Self::Bool => write!(f, "bool"),
            Self::U8 => write!(f, "u8"),
            Self::I32 => write!(f, "i32"),
            Self::I64 => write!(f, "i64"),
            Self::U64 => write!(f, "u64"),
            Self::F32 => write!(f, "f32"),
            Self::F64 => write!(f, "f64"),
            Self::Str => write!(f, "str"),
            Self::Rid => write!(f, "RID"),
            Self::Struct(id) => write!(f, "struct#{}:{}", id.module.0, id.index),
            Self::RefStruct(id) => write!(f, "ref struct#{}:{}", id.module.0, id.index),
            Self::ArenaStruct(id) => write!(f, "arena struct#{}:{}", id.module.0, id.index),
            Self::Enum(id) => write!(f, "enum#{}:{}", id.module.0, id.index),
            Self::Interface(id) => write!(f, "interface#{}:{}", id.module.0, id.index),
            Self::Optional(inner) => write!(f, "?{inner}"),
            Self::Result(inner) => write!(f, "!{inner}"),
            Self::Weak(inner) => write!(f, "weak ?{inner}"),
            Self::Slice(elem) => write!(f, "[]{elem}"),
            Self::DynArray(elem) => write!(f, "[..]{elem}"),
            Self::Map(k, v) => write!(f, "[{k}]{v}"),
            Self::Fn {
                params,
                ret,
            } => {
                write!(f, "fn(")?;
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{p}")?;
                }
                write!(f, ") -> {ret}")
            }
            Self::Module(id) => write!(f, "module#{}", id.0),
            Self::BuiltinNamed(name) => write!(f, "{name}"),
            Self::Error => write!(f, "<error>"),
            Self::Unknown => write!(f, "<unknown>"),
        }
    }
}
