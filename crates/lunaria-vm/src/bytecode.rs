//! 32-bit fixed-width instruction set (`ABC` / `AD` / `E(i24)`) and `.lbc` binary format.

use std::fmt;

/// `.lbc` magic header: `"LUNA"` (`0x4C554E41`).
pub const LBC_MAGIC: u32 = 0x4C55_4E41;

/// Current `.lbc` bytecode format version.
pub const LBC_VERSION: u16 = 3;

/// `.lbc` header flag indicating a trailing `host_imports` section before the CRC32.
pub const LBC_FLAG_HAS_HOST_IMPORTS: u16 = 1 << 0;

/// `.lbc` header flag indicating a trailing `debug` section before the CRC32.
pub const LBC_FLAG_HAS_DEBUG_INFO: u16 = 1 << 1;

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
    WeakNew = 0x1B,
    WeakUpgrade = 0x1C,
    ArenaAlloc = 0x1D,
    JmpUnlessEq = 0x1E,
    JmpUnlessLtI64 = 0x1F,
    JmpUnlessLeI64 = 0x20,
    AddI64Imm = 0x21,
    LoopIfLtI64 = 0x22,
    LoopIfLeI64 = 0x23,
    LoopIfLtI64Const = 0x24,
    Mov2 = 0x25,
    RemI64 = 0x26,
    BitAnd = 0x27,
    BitOr = 0x28,
    BitXor = 0x29,
    Shl = 0x2A,
    Shr = 0x2B,
    LoadField = 0x2C,
    StoreField = 0x2D,
    ArrayNew = 0x2E,
    ArrayLoad = 0x2F,
    ArrayStore = 0x30,
    ArrayLen = 0x31,
    ArraySlice = 0x32,
    ArrayPush = 0x33,
    LoadStr = 0x34,
    CmpEqStr = 0x35,
    CmpEqF64 = 0x36,
    CmpLtF64 = 0x37,
    CmpLeF64 = 0x38,
    MapFind = 0x39,
    RemU64 = 0x3A,
    ShrU64 = 0x3B,
    DivU64 = 0x3C,
    CmpLtU64 = 0x3D,
    CmpLeU64 = 0x3E,
    ArrHdr = 0x3F,
    ElemAddr = 0x40,
    BoundsCheck = 0x41,
    ElemAddrUnchecked = 0x42,
    PtrAdd8 = 0x43,
    PtrAdd16 = 0x44,
    ArrGet1Raw = 0x45,
    ArrSet1Raw = 0x46,
    LoadOff = 0x47,
    StoreOff = 0x48,
    CopySlots = 0x49,
    ArrGet1 = 0x4A,
    ArrSet1 = 0x4B,
    JmpUnlessNe = 0x4C,
    JmpUnlessGtI64 = 0x4D,
    JmpUnlessGeI64 = 0x4E,
    JmpUnlessLtI64Imm = 0x4F,
    JmpUnlessEqImm = 0x50,
    LoopIfGtI64 = 0x51,
    Retain = 0x52,
    Release = 0x53,
    PtrAddScaled = 0x54,
    MapNew = 0x55,
    MapInsert = 0x56,
    MapGet = 0x57,
    Cast = 0x58,
    StrRetain = 0x59,
    StrRelease = 0x5A,
    StrLen = 0x5B,
    StrConcat = 0x5C,
    StrSlice = 0x5D,
    FmtNew = 0x5E,
    FmtPush = 0x5F,
    FmtFinish = 0x60,
    MapNext = 0x61,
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
/// `Mov2` copies two consecutive slots from B to A safely even when overlapping.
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

    /// Encodes an `E(i24)` instruction, returning an error if `offset` is outside `[I24_MIN, I24_MAX]`.
    pub const fn try_e(op: Opcode, offset: i32) -> Result<Self, &'static str> {
        if offset < I24_MIN || offset > I24_MAX {
            return Err("i24 offset out of range");
        }
        let word = (op as u32) | (((offset as u32) & 0x00FF_FFFF) << 8);
        Ok(Self(word))
    }

    /// Encodes an `E(i24)` instruction. Panics if `offset` is outside `[I24_MIN, I24_MAX]`.
    pub const fn e(op: Opcode, offset: i32) -> Self {
        match Self::try_e(op, offset) {
            Ok(insn) => insn,
            Err(msg) => panic!("{}", msg),
        }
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
    InvalidFunctionEntryPc {
        fn_index: usize,
        entry_pc: u32,
        code_len: usize,
    },
    InvalidDebugFileId {
        line_index: usize,
        file_id: u32,
        files_len: usize,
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
            Self::InvalidFunctionEntryPc {
                fn_index,
                entry_pc,
                code_len,
            } => write!(
                f,
                "function #{fn_index} entry_pc {entry_pc} out of bounds for code_len {code_len}"
            ),
            Self::InvalidDebugFileId {
                line_index,
                file_id,
                files_len,
            } => write!(
                f,
                "debug line #{line_index} file_id {file_id} out of bounds for {files_len} file(s)"
            ),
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

/// A single PC -> `(file_id, line)` transition in [`DebugInfo::line_table`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineEntry {
    pub pc: u32,
    pub file_id: u32,
    pub line: u32,
}

/// Optional debug metadata embedded in a `.lbc` module (omitted when stripped).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugInfo {
    pub files: Vec<String>,
    pub func_names: Vec<String>,
    pub line_table: Vec<LineEntry>,
}

impl DebugInfo {
    /// Records a line transition at `pc`, coalescing consecutive identical locations or same-PC entries.
    pub fn push_line(&mut self, pc: u32, file_id: u32, line: u32) {
        if let Some(last) = self.line_table.last_mut() {
            if last.file_id == file_id && last.line == line {
                return;
            }
            if last.pc == pc {
                last.file_id = file_id;
                last.line = line;
                return;
            }
        }
        self.line_table.push(LineEntry {
            pc,
            file_id,
            line,
        });
    }

    /// Looks up `(file_path, 1-based line)` for bytecode `pc` via binary search.
    pub fn lookup_location(&self, pc: u32) -> Option<(&str, u32)> {
        if self.line_table.is_empty() {
            return None;
        }
        let idx = match self.line_table.binary_search_by_key(&pc, |e| e.pc) {
            Ok(i) => i,
            Err(0) => return None,
            Err(i) => i - 1,
        };
        let entry = self.line_table[idx];
        let file = self.files.get(entry.file_id as usize)?.as_str();
        Some((file, entry.line))
    }

    /// Returns the debug name for bytecode function index `fn_id`.
    pub fn func_name(&self, fn_id: usize) -> Option<&str> {
        self.func_names.get(fn_id).map(String::as_str)
    }
}

/// A compiled Lunaria bytecode module (`.lbc`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Module {
    pub functions: Vec<FunctionMeta>,
    pub constants: Vec<u64>,
    pub code: Vec<Instruction>,
    pub host_imports: Vec<String>,
    pub debug: Option<DebugInfo>,
}

impl Module {
    pub fn new(functions: Vec<FunctionMeta>, constants: Vec<u64>, code: Vec<Instruction>) -> Self {
        Self {
            functions,
            constants,
            code,
            host_imports: Vec::new(),
            debug: None,
        }
    }

    pub fn with_host_imports(mut self, host_imports: Vec<String>) -> Self {
        self.host_imports = host_imports;
        self
    }

    pub fn with_debug(mut self, debug: Option<DebugInfo>) -> Self {
        self.debug = debug;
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
        let mut flags = 0_u16;
        if !self.host_imports.is_empty() {
            flags |= LBC_FLAG_HAS_HOST_IMPORTS;
        }
        if self.debug.is_some() {
            flags |= LBC_FLAG_HAS_DEBUG_INFO;
        }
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

        if let Some(dbg) = &self.debug {
            encode_str_vec(&mut out, &dbg.files);
            encode_str_vec(&mut out, &dbg.func_names);
            encode_uleb32(&mut out, dbg.line_table.len() as u32);
            let mut prev_pc = 0_u32;
            let mut prev_line = 0_i64;
            for entry in &dbg.line_table {
                encode_uleb32(&mut out, entry.pc.saturating_sub(prev_pc));
                encode_uleb32(&mut out, entry.file_id);
                let delta = i64::from(entry.line) - prev_line;
                let zz = ((delta << 1) ^ (delta >> 63)) as u32;
                encode_uleb32(&mut out, zz);
                prev_pc = entry.pc;
                prev_line = i64::from(entry.line);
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
        if (flags & !(LBC_FLAG_HAS_HOST_IMPORTS | LBC_FLAG_HAS_DEBUG_INFO)) != 0 {
            return Err(DecodeError::UnexpectedEof);
        }

        let func_count = r.u32_le()? as usize;
        let const_count = r.u32_le()? as usize;
        let code_count = r.u32_le()? as usize;

        let funcs_bytes = func_count.checked_mul(8).ok_or(DecodeError::UnexpectedEof)?;
        let consts_bytes = const_count.checked_mul(8).ok_or(DecodeError::UnexpectedEof)?;
        let code_bytes = code_count.checked_mul(4).ok_or(DecodeError::UnexpectedEof)?;
        let fixed_bytes = funcs_bytes
            .checked_add(consts_bytes)
            .and_then(|n| n.checked_add(code_bytes))
            .ok_or(DecodeError::UnexpectedEof)?;
        if fixed_bytes > r.0.len() {
            return Err(DecodeError::UnexpectedEof);
        }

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
            if count.checked_mul(4).is_none_or(|n| n > r.0.len()) {
                return Err(DecodeError::UnexpectedEof);
            }
            host_imports.reserve(count.min(1024));
            for _ in 0..count {
                let len = r.u32_le()? as usize;
                let (head, tail) = r.0.split_at_checked(len).ok_or(DecodeError::UnexpectedEof)?;
                r.0 = tail;
                let s = std::str::from_utf8(head).map_err(|_| DecodeError::UnexpectedEof)?;
                host_imports.push(s.to_owned());
            }
        }

        let debug = if (flags & LBC_FLAG_HAS_DEBUG_INFO) != 0 {
            let files = r.str_vec()?;
            let func_names = r.str_vec()?;
            let line_count = r.uleb32()? as usize;
            if line_count.checked_mul(3).is_none_or(|n| n > r.0.len()) {
                return Err(DecodeError::UnexpectedEof);
            }
            let mut line_table = Vec::with_capacity(line_count.min(1024));
            let mut pc = 0_u32;
            let mut line = 0_i64;
            for _ in 0..line_count {
                pc = pc.checked_add(r.uleb32()?).ok_or(DecodeError::UnexpectedEof)?;
                let file_id = r.uleb32()?;
                let zz = r.uleb32()?;
                let delta = ((zz >> 1) as i32) ^ -((zz & 1) as i32);
                line += i64::from(delta);
                if line < 0 || line > i64::from(u32::MAX) {
                    return Err(DecodeError::UnexpectedEof);
                }
                line_table.push(LineEntry {
                    pc,
                    file_id,
                    line: line as u32,
                });
            }
            Some(DebugInfo {
                files,
                func_names,
                line_table,
            })
        } else {
            None
        };

        if !r.0.is_empty() {
            return Err(DecodeError::TrailingBytes);
        }

        for (fn_index, func) in functions.iter().enumerate() {
            if (func.entry_pc as usize) >= code.len() {
                return Err(DecodeError::InvalidFunctionEntryPc {
                    fn_index,
                    entry_pc: func.entry_pc,
                    code_len: code.len(),
                });
            }
        }
        if let Some(dbg) = &debug {
            for (line_index, entry) in dbg.line_table.iter().enumerate() {
                if (entry.file_id as usize) >= dbg.files.len() {
                    return Err(DecodeError::InvalidDebugFileId {
                        line_index,
                        file_id: entry.file_id,
                        files_len: dbg.files.len(),
                    });
                }
            }
        }

        Ok(Self {
            functions,
            constants,
            code,
            host_imports,
            debug,
        })
    }
}

fn encode_str_vec(out: &mut Vec<u8>, items: &[String]) {
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for s in items {
        let bytes = s.as_bytes();
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
    }
}

fn encode_uleb32(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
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

    fn uleb32(&mut self) -> Result<u32, DecodeError> {
        let mut out = 0_u32;
        let mut shift = 0_u32;
        loop {
            let [b] = self.take()?;
            if shift >= 32 || (shift == 28 && (b & 0xF0) != 0) {
                return Err(DecodeError::UnexpectedEof);
            }
            out |= u32::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
            shift += 7;
        }
    }

    fn str_vec(&mut self) -> Result<Vec<String>, DecodeError> {
        let count = self.u32_le()? as usize;
        if count.checked_mul(4).is_none_or(|n| n > self.0.len()) {
            return Err(DecodeError::UnexpectedEof);
        }
        let mut out = Vec::with_capacity(count.min(1024));
        for _ in 0..count {
            let len = self.u32_le()? as usize;
            let (head, tail) = self.0.split_at_checked(len).ok_or(DecodeError::UnexpectedEof)?;
            self.0 = tail;
            let s = std::str::from_utf8(head).map_err(|_| DecodeError::UnexpectedEof)?;
            out.push(s.to_owned());
        }
        Ok(out)
    }
}
