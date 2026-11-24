//! 32-bit fixed-width instruction set (`ABC` / `AD` / `E(i24)`) and `.lbc` binary format.

use std::fmt;

/// `.lbc` magic header: `"LUNA"` (`0x4C554E41`).
pub const LBC_MAGIC: u32 = 0x4C55_4E41;

/// Current `.lbc` bytecode format version.
pub const LBC_VERSION: u16 = 1;

/// Minimum signed 24-bit jump offset (`-2^23`).
pub const I24_MIN: i32 = -(1 << 23);

/// Maximum signed 24-bit jump offset (`2^23 - 1`).
pub const I24_MAX: i32 = (1 << 23) - 1;

/// 8-bit VM opcode matching `enum LunariaOpcode` in `csrc/vm_context.h`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Opcode {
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
}

impl Opcode {
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0x00 => Some(Self::Nop),
            0x01 => Some(Self::Halt),
            0x02 => Some(Self::Mov),
            0x03 => Some(Self::LoadImm),
            0x04 => Some(Self::LoadConst),
            0x05 => Some(Self::AddI64),
            0x06 => Some(Self::SubI64),
            0x07 => Some(Self::MulI64),
            0x08 => Some(Self::DivI64),
            0x09 => Some(Self::AddF64),
            0x0A => Some(Self::SubF64),
            0x0B => Some(Self::MulF64),
            0x0C => Some(Self::DivF64),
            0x0D => Some(Self::CmpEq),
            0x0E => Some(Self::CmpLtI64),
            0x0F => Some(Self::CmpLeI64),
            0x10 => Some(Self::Jmp),
            0x11 => Some(Self::JmpIf),
            0x12 => Some(Self::JmpIfNot),
            0x13 => Some(Self::JmpBack),
            0x14 => Some(Self::Call),
            0x15 => Some(Self::Ret),
            0x16 => Some(Self::CallHost),
            0x17 => Some(Self::Yield),
            0x18 => Some(Self::CtxPush),
            0x19 => Some(Self::CtxPop),
            0x1A => Some(Self::ArcAlloc),
            0x1B => Some(Self::RcInc),
            0x1C => Some(Self::RcDec),
            0x1D => Some(Self::WeakNew),
            0x1E => Some(Self::WeakUpgrade),
            0x1F => Some(Self::ArenaAlloc),
            _ => None,
        }
    }
}

/// A 32-bit fixed-width Lunaria VM instruction.
///
/// Formats:
/// - `ABC`: `[ C: u8 (24..31) ][ B: u8 (16..23) ][ A: u8 (8..15) ][ Op: u8 (0..7) ]`
/// - `AD`:  `[ D: u16/i16 (16..31) ][ A: u8 (8..15) ][ Op: u8 (0..7) ]`
/// - `E`:   `[ E: i24 (8..31) ][ Op: u8 (0..7) ]`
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
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => write!(f, "unexpected end of .lbc stream"),
            Self::InvalidMagic(m) => write!(f, "invalid .lbc magic: 0x{m:08X}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported .lbc version: {v}"),
            Self::TrailingBytes => write!(f, "trailing bytes after .lbc payload"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// A compiled Lunaria bytecode module (`.lbc`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Module {
    pub functions: Vec<FunctionMeta>,
    pub constants: Vec<u64>,
    pub code: Vec<Instruction>,
}

impl Module {
    pub fn new(functions: Vec<FunctionMeta>, constants: Vec<u64>, code: Vec<Instruction>) -> Self {
        Self {
            functions,
            constants,
            code,
        }
    }

    /// Encodes the module into the `.lbc` binary format.
    ///
    /// Header layout:
    /// - `[0..4]`: Magic `0x4C554E41` big-endian (`"LUNA"`)
    /// - `[4..6]`: Version `u16` LE
    /// - `[6..8]`: Flags `u16` LE (reserved, 0)
    /// - `[8..12]`: Function count `u32` LE
    /// - `[12..16]`: Constant count `u32` LE
    /// - `[16..20]`: Instruction count `u32` LE
    /// - Functions: `count * (entry_pc: u32 LE, num_params: u8, max_stack_size: u8, pad: [u8; 2])`
    /// - Constants: `count * u64 LE`
    /// - Code: `count * u32 LE`
    pub fn encode(&self) -> Vec<u8> {
        let total = 20 + self.functions.len() * 8 + self.constants.len() * 8 + self.code.len() * 4;
        let mut out = Vec::with_capacity(total);

        out.extend_from_slice(&LBC_MAGIC.to_be_bytes());
        out.extend_from_slice(&LBC_VERSION.to_le_bytes());
        out.extend_from_slice(&0_u16.to_le_bytes());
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

        out
    }

    /// Decodes a `.lbc` binary payload into a [`Module`].
    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut cursor = 0;

        let magic = read_u32_be(bytes, &mut cursor)?;
        if magic != LBC_MAGIC {
            return Err(DecodeError::InvalidMagic(magic));
        }

        let version = read_u16_le(bytes, &mut cursor)?;
        if version != LBC_VERSION {
            return Err(DecodeError::UnsupportedVersion(version));
        }
        let _flags = read_u16_le(bytes, &mut cursor)?;

        let func_count = read_u32_le(bytes, &mut cursor)? as usize;
        let const_count = read_u32_le(bytes, &mut cursor)? as usize;
        let code_count = read_u32_le(bytes, &mut cursor)? as usize;

        let mut functions = Vec::with_capacity(func_count);
        for _ in 0..func_count {
            let entry_pc = read_u32_le(bytes, &mut cursor)?;
            let num_params = read_u8(bytes, &mut cursor)?;
            let max_stack_size = read_u8(bytes, &mut cursor)?;
            let _pad0 = read_u8(bytes, &mut cursor)?;
            let _pad1 = read_u8(bytes, &mut cursor)?;
            functions.push(FunctionMeta {
                entry_pc,
                num_params,
                max_stack_size,
            });
        }

        let mut constants = Vec::with_capacity(const_count);
        for _ in 0..const_count {
            constants.push(read_u64_le(bytes, &mut cursor)?);
        }

        let mut code = Vec::with_capacity(code_count);
        for _ in 0..code_count {
            code.push(Instruction(read_u32_le(bytes, &mut cursor)?));
        }

        if cursor != bytes.len() {
            return Err(DecodeError::TrailingBytes);
        }

        Ok(Self {
            functions,
            constants,
            code,
        })
    }
}

fn read_u8(bytes: &[u8], cursor: &mut usize) -> Result<u8, DecodeError> {
    let val = *bytes.get(*cursor).ok_or(DecodeError::UnexpectedEof)?;
    *cursor += 1;
    Ok(val)
}

fn read_u16_le(bytes: &[u8], cursor: &mut usize) -> Result<u16, DecodeError> {
    let slice = bytes.get(*cursor..*cursor + 2).ok_or(DecodeError::UnexpectedEof)?;
    *cursor += 2;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], cursor: &mut usize) -> Result<u32, DecodeError> {
    let slice = bytes.get(*cursor..*cursor + 4).ok_or(DecodeError::UnexpectedEof)?;
    *cursor += 4;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u32_be(bytes: &[u8], cursor: &mut usize) -> Result<u32, DecodeError> {
    let slice = bytes.get(*cursor..*cursor + 4).ok_or(DecodeError::UnexpectedEof)?;
    *cursor += 4;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_le(bytes: &[u8], cursor: &mut usize) -> Result<u64, DecodeError> {
    let slice = bytes.get(*cursor..*cursor + 8).ok_or(DecodeError::UnexpectedEof)?;
    *cursor += 8;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}
