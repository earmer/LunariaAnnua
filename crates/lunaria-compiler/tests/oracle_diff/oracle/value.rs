use std::collections::HashMap;

use lunaria_compiler::{CheckedProgram, Type, TypeDefId};

/// Observable trap kinds produced by the AST oracle.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TrapKind {
    TrapOob,
    TrapNull,
    Fuel,
    StackOverflow,
}

/// Top-level result of executing a program on the AST oracle.
#[derive(Clone, Debug)]
pub enum OracleOutcome {
    Ok(Val),
    Trap(TrapKind),
    CompileError(String),
    Unsupported(String),
}

/// Runtime value in the clean-room `[CORE]` AST oracle.
///
/// Narrow integers (`i32`, `u8`) and `f32` are carried in 64-bit slots per
/// `CORE_SEMANTICS.md` `[types]` 5-7, with truncation/rounding only on `as`.
/// Reference types (`ref struct`, `@arena struct`, `[..]T`, `[]T`, `[K]V`)
/// hold `usize` handles into `Interpreter::heap` rather than `Rc<RefCell<_>>`.
#[derive(Clone, Debug)]
pub enum Val {
    Unit,
    Bool(bool),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(String),
    Enum(i64),
    Struct {
        type_id: TypeDefId,
        fields: Vec<Val>,
    },
    Opt(Option<Box<Val>>),
    RefStruct(Option<usize>),
    Array(usize),
    Slice {
        heap_id: Option<usize>,
        start: usize,
        len: usize,
    },
    Map(usize),
    /// Uncoerced `nil` literal prior to contextual typing.
    Nil,
}

/// Hashable key representation for `[K]V` maps.
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum MapKey {
    I64(i64),
    U64(u64),
    Bool(bool),
    Str(String),
    Enum(i64),
}

impl Val {
    pub fn to_map_key(&self) -> Option<MapKey> {
        match self {
            Self::I64(n) => Some(MapKey::I64(*n)),
            Self::U64(n) => Some(MapKey::U64(*n)),
            Self::Bool(b) => Some(MapKey::Bool(*b)),
            Self::Str(s) => Some(MapKey::Str(s.clone())),
            Self::Enum(tag) => Some(MapKey::Enum(*tag)),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::I64(n) => Some(*n),
            Self::U64(n) => Some(*n as i64),
            Self::Enum(tag) => Some(*tag),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::U64(n) => Some(*n),
            Self::I64(n) => Some(*n as u64),
            _ => None,
        }
    }

    /// Encodes a scalar return value to the 64-bit register pattern expected by the VM.
    pub fn to_vm_bits(&self) -> Option<u64> {
        match self {
            Self::Unit => Some(0),
            Self::Bool(b) => Some(u64::from(*b)),
            Self::I64(n) => Some(*n as u64),
            Self::U64(n) => Some(*n),
            Self::F64(x) => Some(x.to_bits()),
            Self::Enum(tag) => Some(*tag as u64),
            _ => None,
        }
    }
}

/// Heap-allocated mutable objects stored in the interpreter's flat arena.
#[derive(Clone, Debug)]
pub enum HeapObj {
    Struct {
        type_id: TypeDefId,
        fields: Vec<Val>,
    },
    Array(Vec<Val>),
    Map {
        val_ty: Type,
        entries: Vec<(Val, Val)>,
        index: HashMap<MapKey, usize>,
    },
}

impl HeapObj {
    pub fn map_get(&self, key: &MapKey) -> Option<&Val> {
        if let Self::Map {
            entries,
            index,
            ..
        } = self
        {
            index.get(key).map(|&idx| &entries[idx].1)
        } else {
            None
        }
    }

    pub fn map_insert(&mut self, key: Val, key_hash: MapKey, val: Val) {
        if let Self::Map {
            entries,
            index,
            ..
        } = self
        {
            if let Some(&idx) = index.get(&key_hash) {
                entries[idx].1 = val;
            } else {
                let idx = entries.len();
                entries.push((key, val));
                index.insert(key_hash, idx);
            }
        }
    }
}

/// Constructs the exact default value specified in `CORE_SEMANTICS.md` `[types]` 11.
pub fn default_val(
    ty: &Type,
    checked: &CheckedProgram,
    heap: &mut Vec<HeapObj>,
) -> Result<Val, String> {
    match ty {
        Type::Unit => Ok(Val::Unit),
        Type::Bool => Ok(Val::Bool(false)),
        Type::I64 | Type::I32 => Ok(Val::I64(0)),
        Type::U64 | Type::U8 => Ok(Val::U64(0)),
        Type::F64 | Type::F32 => Ok(Val::F64(0.0)),
        Type::Str => Ok(Val::Str(String::new())),
        Type::Enum(_) => Ok(Val::Enum(0)),
        Type::Optional(_) => Ok(Val::Opt(None)),
        Type::RefStruct(_) | Type::ArenaStruct(_) => Ok(Val::RefStruct(None)),
        Type::Slice(_) => Ok(Val::Slice {
            heap_id: None,
            start: 0,
            len: 0,
        }),
        Type::DynArray(_) => {
            let id = heap.len();
            heap.push(HeapObj::Array(Vec::new()));
            Ok(Val::Array(id))
        }
        Type::Map(_, val_ty) => {
            let id = heap.len();
            heap.push(HeapObj::Map {
                val_ty: (**val_ty).clone(),
                entries: Vec::new(),
                index: HashMap::new(),
            });
            Ok(Val::Map(id))
        }
        Type::Struct(id) => {
            let info =
                checked.get_struct(*id).ok_or_else(|| format!("missing struct info for {id:?}"))?;
            let mut fields = Vec::with_capacity(info.fields.len());
            for f in &info.fields {
                fields.push(default_val(&f.ty, checked, heap)?);
            }
            Ok(Val::Struct {
                type_id: *id,
                fields,
            })
        }
        other => Err(format!("type outside [CORE]: {other}")),
    }
}

/// Coerces a value to a contextual target type (`nil` instantiation and `?T` lifting).
pub fn coerce_val(
    val: Val,
    src_ty: Option<&Type>,
    target: &Type,
    checked: &CheckedProgram,
    heap: &mut Vec<HeapObj>,
) -> Result<Val, String> {
    match target {
        Type::Optional(inner) => {
            if matches!(val, Val::Nil) {
                return Ok(Val::Opt(None));
            }
            if matches!(src_ty, Some(t) if t == target) && matches!(val, Val::Opt(_)) {
                return Ok(val);
            }
            if src_ty.is_none() && matches!(val, Val::Opt(_)) {
                return Ok(val);
            }
            let inner_val = coerce_val(val, src_ty, inner, checked, heap)?;
            Ok(Val::Opt(Some(Box::new(inner_val))))
        }
        Type::RefStruct(_) | Type::ArenaStruct(_) => {
            if matches!(val, Val::Nil) {
                Ok(Val::RefStruct(None))
            } else {
                Ok(val)
            }
        }
        _ => {
            if matches!(val, Val::Nil) {
                default_val(target, checked, heap)
            } else {
                Ok(val)
            }
        }
    }
}

/// Checks whether two values are equal under `[num.arith]`, `[str.fmt]`, `[types]`.
pub fn vals_equal(lhs: &Val, rhs: &Val) -> Result<bool, String> {
    match (lhs, rhs) {
        (Val::Bool(a), Val::Bool(b)) => Ok(a == b),
        (Val::I64(a), Val::I64(b)) => Ok(a == b),
        (Val::U64(a), Val::U64(b)) => Ok(a == b),
        (Val::F64(a), Val::F64(b)) => Ok(a == b),
        (Val::Str(a), Val::Str(b)) => Ok(a == b),
        (Val::Enum(a), Val::Enum(b)) => Ok(a == b),
        (Val::RefStruct(a), Val::RefStruct(b)) => Ok(a == b),
        (Val::RefStruct(a), Val::Nil) | (Val::Nil, Val::RefStruct(a)) => Ok(a.is_none()),
        (Val::Opt(a), Val::Nil) | (Val::Nil, Val::Opt(a)) => Ok(a.is_none()),
        (Val::Nil, Val::Nil) => Ok(true),
        (Val::Opt(None), Val::Opt(None)) => Ok(true),
        (Val::Opt(Some(_)), Val::Opt(None)) | (Val::Opt(None), Val::Opt(Some(_))) => Ok(false),
        (Val::Opt(Some(a)), Val::Opt(Some(b))) => vals_equal(a, b),
        (Val::Opt(Some(a)), other) | (other, Val::Opt(Some(a))) => vals_equal(a, other),
        (Val::Opt(None), _) | (_, Val::Opt(None)) => Ok(false),
        (
            Val::Struct {
                type_id: ta,
                fields: fa,
            },
            Val::Struct {
                type_id: tb,
                fields: fb,
            },
        ) if ta == tb && fa.len() == fb.len() => {
            for (x, y) in fa.iter().zip(fb.iter()) {
                if !vals_equal(x, y)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        (Val::Array(a), Val::Array(b)) => Ok(a == b),
        (Val::Map(a), Val::Map(b)) => Ok(a == b),
        _ => Err(format!("unsupported equality operands: {lhs:?} vs {rhs:?}")),
    }
}
