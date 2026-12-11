//! 32-bit register VM and C99 `musttail` dispatch kernel for Lunaria.
//!
//! See `SPECIFICATION.md` §§2, 3.3–3.4, and §5.

pub mod arc;
pub mod bytecode;
pub mod context;
pub mod host;
pub mod vm;

pub use arc::{ArcHeap, ArcObject, LunaStr};
pub use bytecode::{
    DebugInfo, DecodeError, FunctionMeta, I24_MAX, I24_MIN, Instruction, LBC_FLAG_HAS_DEBUG_INFO,
    LBC_FLAG_HAS_HOST_IMPORTS, LBC_MAGIC, LBC_VERSION, LineEntry, Module, Opcode,
};
pub use context::{
    CallFrame, FuncEntry, HostFn, MAX_CALL_DEPTH, STATUS_OK, STATUS_TRAP_FUEL, STATUS_TRAP_OOB,
    STATUS_TRAP_OOM, VmContext, VmStatus,
};
pub use host::{HostCall, HostClosure, HostEntry, HostRegistry};
pub use vm::{
    DEFAULT_CTX_CAP, DEFAULT_FUEL, DEFAULT_REGS_CAP, StackFrame, StackTrace, Vm, VmConfig,
    host_read_reg, host_write_reg,
};
