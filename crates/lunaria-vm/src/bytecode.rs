//! 32-bit fixed-width instruction set (`ABC` / `AD` / `E(i24)`) and `.lbc` binary format.

use std::fmt;

/// `.lbc` magic header: `"LUNA"` (`0x4C554E41`).
pub const LBC_MAGIC: u32 = 0x4C55_4E41;

/// Current `.lbc` bytecode format version.
pub const LBC_VERSION: u16 = 1;

/// `.lbc` header flag indicating a trailing `host_imports` section before the CRC32.
pub const LBC_FLAG_HAS_HOST_IMPORTS: u16 = 1 << 0;

/// Minimum signed 24-bit jump offset (`-2^23`).
pub const I24_MIN: i32 = -(1 << 23);

/// Maximum signed 24-bit jump offset (`2^23 - 1`).
pub const I24_MAX: i32 = (1 << 23) - 1;

macro_rules! define_opcodes {
    ($($name:ident = $val:expr),+ $(,)?) => {
        /// 8-bit VM opcode matching `enum LunariaOpcode` in `csrc/vm_context.h`.
        #[repr(u8)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Opcode {
            $($name = $val),+
        }

        impl Opcode {
            pub const fn from_u8(raw: u8) -> Option<Self> {
                match raw {
                    $($val => Some(Self::$name),)+
                    _ => None,
                }
            }
        }
    };
}

define_opcodes!(
    Nop = 0x00,
    Halt = 0x01,
    Mov = 0x02,
    LoadImm = 0x03,
    LoadConst = 0x04,
    AddI64 = 0x05,
    SubI64 = 0x06,
    MulI64 = 0x07,
    DivI64 = 0x08,
    AddF64 = 0x09,
    SubF64 = 0x0A,
    MulF64 = 0x0B,
    DivF64 = 0x0C,
    CmpEq = 0x0D,
    CmpLtI64 = 0x0E,
    CmpLeI64 = 0x0F,
    Jmp = 0x10,
    JmpIf = 0x11,
    JmpIfNot = 0x12,
    JmpBack = 0x13,
    Call = 0x14,
    Ret = 0x15,
    CallHost = 0x16,
    Yield = 0x17,
    CtxPush = 0x18,
    CtxPop = 0x19,
    ArcAlloc = 0x1A,
    RcInc = 0x1B,
    RcDec = 0x1C,
    WeakNew = 0x1D,
    WeakUpgrade = 0x1E,
    ArenaAlloc = 0x1F,
    JmpUnlessEq = 0x20,
    JmpUnlessLtI64 = 0x21,
    JmpUnlessLeI64 = 0x22,
    AddI64Imm = 0x23,
    LoopIfLtI64 = 0x24,
    LoopIfLeI64 = 0x25,
    LoopIfLtI64Const = 0x26,
    Mov2 = 0x27,
    RemI64 = 0x28,
    BitAnd = 0x29,
    BitOr = 0x2A,
    BitXor = 0x2B,
    Shl = 0x2C,
    Shr = 0x2D,
    LoadField = 0x2E,
    StoreField = 0x2F,
    LoadArenaField = 0x30,
    StoreArenaField = 0x31,
    ArrayNew = 0x32,
    ArrayLoad = 0x33,
    ArrayStore = 0x34,
    ArrayLen = 0x35,
    ArraySlice = 0x36,
    ArrayPush = 0x37,
    LoadStr = 0x38,
    CmpEqStr = 0x39,
    CmpEqF64 = 0x3A,
    CmpLtF64 = 0x3B,
    CmpLeF64 = 0x3C,
    MapFind = 0x3D,
    RemU64 = 0x3E,
    ShrU64 = 0x3F,
    DivU64 = 0x40,
    CmpLtU64 = 0x41,
    CmpLeU64 = 0x42,
    ArrHdr = 0x43,
    ElemAddr = 0x44,
    BoundsCheck = 0x45,
    ElemAddrUnchecked = 0x46,
    PtrAdd8 = 0x47,
    PtrAdd16 = 0x48,
    ArrGet1Raw = 0x49,
    ArrSet1Raw = 0x4A,
    LoadOff = 0x4B,
    StoreOff = 0x4C,
    CopySlots = 0x4D,
    ArrGet1 = 0x4E,
    ArrSet1 = 0x4F,
    JmpUnlessNe = 0x50,
    JmpUnlessGtI64 = 0x51,
    JmpUnlessGeI64 = 0x52,
    JmpUnlessLtI64Imm = 0x53,
    JmpUnlessEqImm = 0x54,
    LoopIfGtI64 = 0x55,
    Retain = 0x56,
    Release = 0x57,
    PtrAddScaled = 0x58,
    MapNew = 0x59,
    MapInsert = 0x5A,
    MapGet = 0x5B,
    Cast = 0x5C,
    StrRetain = 0x5D,
    StrRelease = 0x5E,
    StrLen = 0x5F,
    StrConcat = 0x60,
    StrSlice = 0x61,
    FmtNew = 0x62,
    FmtPush = 0x63,
    FmtFinish = 0x64,
);

/// A 32-bit fixed-width Lunaria VM instruction.
///
/// Formats:
/// - `ABC`: `[ C: u8 (24..31) ][ B: u8 (16..23) ][ A: u8 (8..15) ][ Op: u8 (0..7) ]`
/// - `AD`:  `[ D: u16/i16 (16..31) ][ A: u8 (8..15) ][ Op: u8 (0..7) ]`
/// - `E`:   `[ E: i24 (8..31) ][ Op: u8 (0..7) ]`
///
/// `JmpUnless*` compares registers A and B, then branches on false. The following
/// word holds the signed D displacement relative to that word.
/// `AddI64Imm` adds a signed C immediate to register B with wrapping arithmetic.
/// `LoopIf*` charges fuel, compares A and B, and jumps backwards by C words on true.
/// `LoopIfLtI64Const` uses B as a constant-pool index.
/// `Mov2` copies two consecutive slots in ascending order from B to A.
/// Shifts use the low six bits of C's register value. `Shr` sign-extends and
/// `ShrU64` zero-extends. Signed remainder uses the dividend's sign.
///
/// `ArrayNew` writes a handle to A with element width B. `ArrayPush` appends C
/// slots starting at B to the array in A. `ArrayLen` reads an array or slice in
/// B and writes the length to A. C is nonzero for a slice.
/// `ArrayLoad` and `ArrayStore` transfer slots at A to or from the element in
/// B at index C. The following ABC word gives slot count, field offset and
/// whether B is a slice.
/// `ArraySlice` writes a two-slot view at A of the collection in B. The next
/// word's A operand encodes slice input (bit 0), inclusive upper bound (bit 1),
/// and full range (bit 2). Otherwise C and C+1 contain the endpoints.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Instruction(pub u32);

impl Instruction {
    pub const fn abc(op: Opcode, a: u8, b: u8, c: u8) -> Self {
        let word = (op as u32) | ((a as u32) << 8) | ((b as u32) << 16) | ((c as u32) << 24);
        Self(word)
    }

    pub const fn ad(op: Opcode, a: u8, d: u16) -> Self {
        let word = (op as u32) | ((a as u32) << 8) | ((d as u32) << 16);
        Self(word)
    }

    pub const fn ad_signed(op: Opcode, a: u8, d: i16) -> Self {
        Self::ad(op, a, d as u16)
    }

    /// Encodes an `E(i24)` instruction. Panics if `offset` is outside `[I24_MIN, I24_MAX]`.
    pub const fn e(op: Opcode, offset: i32) -> Self {
        assert!(offset >= I24_MIN && offset <= I24_MAX, "i24 offset out of range");
        let word = (op as u32) | (((offset as u32) & 0x00FF_FFFF) << 8);
        Self(word)
    }

    pub const fn raw(self) -> u32 {
        self.0
    }

    pub const fn op_raw(self) -> u8 {
        (self.0 & 0xFF) as u8
    }

    pub const fn opcode(self) -> Option<Opcode> {
        Opcode::from_u8(self.op_raw())
    }

    pub const fn a(self) -> u8 {
        ((self.0 >> 8) & 0xFF) as u8
    }

    pub const fn b(self) -> u8 {
        ((self.0 >> 16) & 0xFF) as u8
    }

    pub const fn c(self) -> u8 {
        ((self.0 >> 24) & 0xFF) as u8
    }

    pub const fn d(self) -> u16 {
        ((self.0 >> 16) & 0xFFFF) as u16
    }

    pub const fn sd(self) -> i16 {
        self.d() as i16
    }

    pub const fn e_offset(self) -> i32 {
        (self.0 as i32) >> 8
    }
}

/// Function metadata stored in a `.lbc` module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FunctionMeta {
    pub entry_pc: u32,
    pub num_params: u8,
    pub max_stack_size: u8,
}

/// Errors returned when decoding a `.lbc` binary module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    UnexpectedEof,
    InvalidMagic(u32),
    UnsupportedVersion(u16),
    TrailingBytes,
    ChecksumMismatch {
        expected: u32,
        actual: u32,
    },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "unexpected end of .lbc stream"),
            Self::InvalidMagic(m) => write!(f, "invalid .lbc magic: 0x{m:08X}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported .lbc version: {v}"),
            Self::TrailingBytes => write!(f, "trailing bytes after .lbc payload"),
            Self::ChecksumMismatch {
                expected,
                actual,
            } => {
                write!(f, ".lbc CRC32 mismatch: expected 0x{expected:08X}, got 0x{actual:08X}")
            }
        }
    }
}

/// Standard IEEE 802.3 CRC32 for `.lbc` integrity verification.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

impl std::error::Error for DecodeError {}

/// A compiled Lunaria bytecode module (`.lbc`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Module {
    pub functions: Vec<FunctionMeta>,
    pub constants: Vec<u64>,
    pub code: Vec<Instruction>,
    pub host_imports: Vec<String>,
}

impl Module {
    pub fn new(functions: Vec<FunctionMeta>, constants: Vec<u64>, code: Vec<Instruction>) -> Self {
        Self {
            functions,
            constants,
            code,
            host_imports: Vec::new(),
        }
    }

    pub fn with_host_imports(mut self, host_imports: Vec<String>) -> Self {
        self.host_imports = host_imports;
        self
    }

    /// Encodes the module into the `.lbc` binary format.
    ///
    /// Header layout:
    /// - `[0..4]`: Magic `0x4C554E41` big-endian (`"LUNA"`)
    /// - `[4..6]`: Version `u16` LE
    /// - `[6..8]`: Flags `u16` LE (`LBC_FLAG_HAS_HOST_IMPORTS = 1 << 0`)
    /// - `[8..12]`: Function count `u32` LE
    /// - `[12..16]`: Constant count `u32` LE
    /// - `[16..20]`: Instruction count `u32` LE
    /// - Functions: `count * (entry_pc: u32 LE, num_params: u8, max_stack_size: u8, pad: [u8; 2])`
    /// - Constants: `count * u64 LE`
    /// - Code: `count * u32 LE`
    /// - Optional `host_imports` (when `LBC_FLAG_HAS_HOST_IMPORTS` is set): `count: u32 LE`, followed by `count` length-prefixed UTF-8 strings (`len: u32 LE`, `bytes`)
    /// - Trailing checksum: IEEE 802.3 CRC32 (`u32` LE) over all preceding bytes
    pub fn encode(&self) -> Vec<u8> {
        let flags = if self.host_imports.is_empty() {
            0_u16
        } else {
            LBC_FLAG_HAS_HOST_IMPORTS
        };
        let total =
            20 + self.functions.len() * 8 + self.constants.len() * 8 + self.code.len() * 4 + 4;
        let mut out = Vec::with_capacity(total);

        out.extend_from_slice(&LBC_MAGIC.to_be_bytes());
        out.extend_from_slice(&LBC_VERSION.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&(self.functions.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.constants.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.code.len() as u32).to_le_bytes());

        for func in &self.functions {
            out.extend_from_slice(&func.entry_pc.to_le_bytes());
            out.push(func.num_params);
            out.push(func.max_stack_size);
            out.extend_from_slice(&[0, 0]);
        }

        for &c in &self.constants {
            out.extend_from_slice(&c.to_le_bytes());
        }

        for &insn in &self.code {
            out.extend_from_slice(&insn.raw().to_le_bytes());
        }

        if !self.host_imports.is_empty() {
            out.extend_from_slice(&(self.host_imports.len() as u32).to_le_bytes());
            for name in &self.host_imports {
                let bytes = name.as_bytes();
                out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
                out.extend_from_slice(bytes);
            }
        }

        let checksum = crc32(&out);
        out.extend_from_slice(&checksum.to_le_bytes());

        out
    }

    /// Decodes a `.lbc` binary payload into a [`Module`], verifying its trailing CRC32 checksum.
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        if bytes.len() < 24 {
            return Err(DecodeError::UnexpectedEof);
        }
        let (payload, crc_bytes) = bytes.split_at(bytes.len() - 4);
        let expected = u32::from_le_bytes(crc_bytes.try_into().expect("4 bytes"));
        let actual = crc32(payload);
        if expected != actual {
            // Still surface InvalidMagic/UnsupportedVersion for header-level corruption tests.
            let magic = u32::from_be_bytes(payload[0..4].try_into().expect("4 bytes"));
            if magic != LBC_MAGIC {
                return Err(DecodeError::InvalidMagic(magic));
            }
            let version = u16::from_le_bytes(payload[4..6].try_into().expect("2 bytes"));
            if version != LBC_VERSION {
                return Err(DecodeError::UnsupportedVersion(version));
            }
            return Err(DecodeError::ChecksumMismatch {
                expected,
                actual,
            });
        }

        let mut r = Reader(payload);

        let magic = u32::from_be_bytes(r.take()?);
        if magic != LBC_MAGIC {
            return Err(DecodeError::InvalidMagic(magic));
        }

        let version = u16::from_le_bytes(r.take()?);
        if version != LBC_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        let flags = u16::from_le_bytes(r.take::<2>()?);

        let func_count = r.u32_le()? as usize;
        let const_count = r.u32_le()? as usize;
        let code_count = r.u32_le()? as usize;

        let functions = (0..func_count)
            .map(|_| {
                let entry_pc = r.u32_le()?;
                let [num_params, max_stack_size, _, _] = r.take()?;
                Ok(FunctionMeta {
                    entry_pc,
                    num_params,
                    max_stack_size,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        let constants = (0..const_count)
            .map(|_| Ok(u64::from_le_bytes(r.take()?)))
            .collect::<Result<Vec<_>, _>>()?;

        let code =
            (0..code_count).map(|_| Ok(Instruction(r.u32_le()?))).collect::<Result<Vec<_>, _>>()?;

        let mut host_imports = Vec::new();
        if (flags & LBC_FLAG_HAS_HOST_IMPORTS) != 0 {
            let count = r.u32_le()? as usize;
            host_imports.reserve(count);
            for _ in 0..count {
                let len = r.u32_le()? as usize;
                let (head, tail) = r.0.split_at_checked(len).ok_or(DecodeError::UnexpectedEof)?;
                r.0 = tail;
                let s = std::str::from_utf8(head).map_err(|_| DecodeError::UnexpectedEof)?;
                host_imports.push(s.to_owned());
            }
        }

        if !r.0.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }

        Ok(Self {
            functions,
            constants,
            code,
            host_imports,
        })
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let (head, tail) = self.0.split_at_checked(N).ok_or(DecodeError::UnexpectedEof)?;
        self.0 = tail;
        Ok(head.try_into().expect("slice length matches N"))
    }

    fn u32_le(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take()?))
    }
}
