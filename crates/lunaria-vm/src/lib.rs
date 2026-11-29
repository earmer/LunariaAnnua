//! 32-bit register VM and C99 `musttail` dispatch kernel for Lunaria.
//!
//! See `SPECIFICATION.md` §§2, 3.3–3.4, and §5.

pub mod arc;
pub mod bytecode;
pub mod context;
pub mod fmt;
pub mod host;
pub mod vm;

pub use arc::{ArcHeap, ArcObject, LunaStr, SSO_MAX_LEN};
pub use bytecode::{
    DebugInfo, DecodeError, FunctionMeta, I24_MAX, I24_MIN, Instruction, LBC_FLAG_HAS_DEBUG_INFO,
    LBC_FLAG_HAS_HOST_IMPORTS, LBC_MAGIC, LBC_VERSION, LineEntry, Module, Opcode,
};
pub use context::{
    CallFrame, FuncEntry, HostFn, MAX_CALL_DEPTH, STATUS_OK, STATUS_TRAP_FUEL, STATUS_TRAP_OOB,
    STATUS_TRAP_OOM, STATUS_YIELDED, VmContext, VmStatus,
};
pub use fmt::{
    FMT_ALIGN_CENTER, FMT_ALIGN_DEFAULT, FMT_ALIGN_LEFT, FMT_ALIGN_RIGHT, FMT_BASE_BIN,
    FMT_BASE_DEC, FMT_BASE_HEX_LOWER, FMT_BASE_HEX_UPPER, FMT_BASE_OCT, FMT_KIND_BOOL,
    FMT_KIND_F64, FMT_KIND_I64, FMT_KIND_STR, FMT_KIND_U64, FMT_NO_PRECISION, FmtSpec,
};
pub use host::{HostCall, HostClosure, HostEntry, HostRegistry};
pub use vm::{
    DEFAULT_CTX_CAP, DEFAULT_FUEL, DEFAULT_REGS_CAP, StackFrame, StackTrace, Vm, VmConfig,
    host_read_reg, host_write_reg,
};
