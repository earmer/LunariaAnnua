# Lunaria Annua (`Lunaria`) 编程语言与虚拟机架构白皮书（v1.2 技术栈定案版）

> **Notice:** This document is a historical architecture/design document and is **non-normative** for core execution semantics.
> The frozen, normative definition of the executable `[CORE]` subset is [`CORE_SEMANTICS.md`](CORE_SEMANTICS.md); where the two differ, `CORE_SEMANTICS.md` wins.

**文档版本：** 1.2.0-FinalStack
**语言全称：** `Lunaria Annua`（通用简称：**`Lunaria`**）
**工程标识：** 源码后缀 `.luna` | 字节码后缀 `.lbc` (`Magic: 0x4C554E41 "LUNA"`) | 编译器 `lunac`
**定位：** 面向跨端高刷图形渲染（Skia）、高带宽双宿主交互（Rust / Go）与端侧毫秒级动态热编译（AI Agent / 插件沙箱）的静态强类型通用字节码语言及虚拟机规范。

---

## v1.2 技术栈定案：字节码分发内核明确采用 C99，彻底移除 Zig 选项

在 v1.1 已确定“Rust 主体 + 少量原生分发内核”的基础上，本版对内核语言选型一锤定音：**采用 C99（`vm_dispatch.c`），由 `cc` crate 在 `build.rs` 中自动编译；不再考虑 Zig，也不依赖 Rust Nightly 的 `become`。最终技术栈为 98% Rust Stable + 2% C99。**

决策依据（工程性价比优先）：

1. **构建工具链零摩擦（最关键）：** `cc` crate 是 Cargo 生态基石，`build.rs` 只需三行即可让 `cargo build` 自动调用系统自带的 Clang / GCC 并把内核静态链入；Go 宿主工程、iOS Xcode 打包机与 GitHub Actions CI 均无需额外安装任何第三方语言编译器。若选 Zig，每台开发机、每个 Docker 容器和每台 iOS 打包机都要固定一个特定 Zig 版本，而 Zig 尚未到 1.0（如 0.13 → 0.14 的 `build.zig` API 破坏性变更），为 300 行代码背上一个易腐烂的编译器依赖，长期维护成本不可接受。
2. **机器码 100% 等价（零性能差距）：** C 的 `__attribute__((musttail)) return next_op(...);` 与 Zig 的 `@call(.always_tail, next_op, ...)` 最终走同一个 LLVM 后端的同一条 `musttail` IR 通道，生成的 ARM64 / x86_64 汇编无字节差异；C 的 Computed Goto（`goto *dispatch_table[opcode]`）降级路径也已由 CPython / Luau 稳定验证 30 年。
3. **可直接复刻现成工业级 C 宏：** Wasm3 `m3_exec.h` 的 `d_m3OpSig`、`M3_MUSTTAIL` 平台探测宏，以及 Luau 的 `LUAU_INSN_A/B/C/D` 解码宏本身就是 C / C++，可近乎原样移植，省去语法翻译与二次验证。
4. **Rust ↔ C 类型同步与调试器支持最成熟：** `cbindgen` 可由 Rust 侧 `#[repr(C)] pub struct VmContext` 自动生成 `vm_context.h`，`vm_dispatch.c` 直接 `#include`，从编译期杜绝字段偏移错位；LLDB / GDB / Xcode Instruments / `cargo flamegraph` 对 Rust 调 C 的栈帧符号与 DWARF 行号支持最完善，不会出现混编 Zig 时偶发的符号修饰或行号跳变。

> Zig 的内存安全设计哲学（`?T`、`!T`、`[]T`、`Frame Arena`）仍被完整吸收，但它们全部由 Lunaria 编译器在编译期实现，运行时与构建链不再依赖 Zig 工具链。

---

## v1.1 核心演进与源码级校准摘要（Changelog from v1.0）

基于对 **Luau、Wasm3、Odin、Nim (`injectdestructors`)、Koka (Perceus)、SlotMap、Bumpalo、Taffy、Makepad、Bytemuck、Wasmtime-Go** 十一大工业级开源项目真实源码的逐行核查，v1.1 版本完成了从“概念架构”到“比特级工程实现”的全面校准：

1. **寄存器窗口失效防护铁律（源自 `Luau lvmexecute.cpp`）：** 废除跨调用缓存寄存器裸指针的做法；`VmContext` 仅持久化相对偏移 `base_offset: u32`，任何可能引发栈扩容或挂起的 `CALL` / `CALL_HOST` 返回后，强制重算 `base = ctx->regs_base + ctx->base_offset`。
2. **指令集与寄存器分配简化（源自 `Luau Bytecode.h & Compiler.cpp`）：** 放弃复杂的线性扫描寄存器分配，确立 **“栈式 `regTop` 纯递增 + RAII `RegScope` 作用域回卷 + 尾部优先 `freeLocalRegs` 槽位复用”**；指令编码统一为 `ABC / AD / E(24-bit)`，避免 16 位跳转溢出时的指令搬家。
3. **编译期 ARC 算法精确化（源自 `Nim injectdestructors.nim`）：** 将“70% 引用计数消除”拆解为可落地的 **60 行 CFG 后向可达性搜索（`isLastReadImpl`）+ 首次写入免析构标记（`nfFirstWrite`）+ 移动置空（`=sink` & `=wasMoved`）+ 只读游标借用（`isCursor`）**，并与 Phase 3 的 Perceus 原地内存复用（Reuse Analysis）彻底解耦。
4. **`RID` 与 `weak ?T` 的位级大一统（源自 `slotmap/src/basic.rs`）：** 废除独立复杂的双计数对象壳，统一采用 **奇偶版本号 `KeyData`（`(NonZeroU32(version | 1) << 32) | index`）**，占用态恒为奇数（非零），直接利用 `0u64` 表示 `?RID` 与 `weak ?T` 的 `nil` 空状态（Niche Optimization）。
5. **`Frame Arena` 向下对齐与 POD 静态铁律（源自 `bumpalo/src/lib.rs`）：** 采用 Chunk 尾部向下递减分配 `(ptr - size) & !(align - 1)`（单条位与指令完成对齐）；由于 `reset()` 不执行逐对象析构，编译器静态强制 Arena 对象内部禁含持有通用 ARC 堆对象的字段。
6. **FFI 零 Padding、Shader `Std140/Metal` 打包与扁平 `UiStyle`（源自 `bytemuck`, `Makepad`, `Taffy`）：** 编译器为 `struct` 自动填充显式归零的 `_pad` 字节以满足 `bytemuck::Pod` 安全切片强转；引入 Makepad 40 行槽位对齐算法实现 SkSL Uniform 双向校验；放弃直接 `memcpy` 非 POD 的 `taffy::Style`，改用 64 字节扁平 `#[repr(C)] LunariaUiStyle` 结构体。

---

## 目录

1. **第一章：生态位与顶层取舍（Why Lunaria & Why Not Others?）**
2. **第二章：实现技术栈与极速分发内核（Rust Stable + C99 `musttail` Kernel）**
3. **第三章：类型系统、内存三驾马车与 Nim 级编译期 ARC 算法**
4. **第四章：语法规范、Odin 级单趟解析器与 Luau 级槽位分配**
5. **第五章：32 位定长字节码 ISA、寄存器重锚定与沙箱安全**
6. **第六章：双宿主（Rust / Go）零拷贝绑定、Bytemuck 安全与 Shader 打包**
7. **第七章：电池级标准库架构（`std.math / ui / gfx / data / runtime`）**
8. **第八章：真实代码量评估、模块依赖拓扑与实施路线图**

---

## 第一章：生态位与顶层取舍（Why & Why Not?）

### 1.1 核心应用场景约束
Lunaria 是一门**100% 纯正、正交的通用嵌入式编程语言**，但其底层原语专门为支撑下一代**高刷动态视觉客户端与数字化沙盘软件**而锻造：
*   **120Hz 零卡顿渲染与物理动力学：** 驱动 Skia 渲染管线、无边界引力聚落光晕、二阶弹簧阻尼连线与出版级断行排版，严禁出现任何 GC 停顿（Stop-The-World Jank）。
*   **iOS 合规的端侧 0.5ms 热编译与 AI 现切界面：** 支持客户端在运行期将 AI Agent 动态生成的源码（如临时透镜 Lens、现切弹窗 Widget、叙事推演节点）在 **0.5ms~1.5ms** 内编译为强类型字节码并挂载运行，不依赖 JIT（不申请 `PROT_EXEC` 内存），且具备编译期自愈诊断与关闭即零痕迹销毁的沙箱能力。
*   **Rust / Go 双宿主物理内存直通：** 消除 FFI 封送（Marshaling）与 Go `cgo` 高频调用税，直接零拷贝读写 SQLite/图/向量混合数据库与 Skia 绘制指令流。

### 1.2 为什么现有语言无法胜任？（Why Not Others?）

| 现有方案 | 真实源码级瓶颈剖析（Why Not?） |
| :--- | :--- |
| **Roblox Luau / Lua 5.4** | **1. 动态标签税：** 寄存器为 16B `TValue`（含 `tt` 类型标签），每次算术与字段访问需做运行时类型分支检查，纯计算吞吐量受限。<br>**2. GC 与封送墙：** 依赖增量式 Mark-Sweep GC；内部 `LuaTable` 与 C/Rust/Go 结构体内存不兼容，向 Skia 传递数千顶点需逐个压栈转换。 |
| **Dart (Flutter)** | **1. 运行时笨重且 iOS 无端侧动态编译：** Dart VM 携带庞大分代 GC，无法作为几百 KB 的静态库嵌入 Go/Rust；在 iOS 上仅支持静态机器码 AOT，无法在端侧以 0.5ms 编译 AI 动态生成的组件代码。<br>**2. 括号地狱：** 深度嵌套的 `children: [...]` 语法噪音高，增加人类阅读负担与 LLM Token 消耗。 |
| **Wasm3 / WAMR (WebAssembly)** | **1. 缺乏端侧微秒级编译器：** 生成 Wasm 需携带庞大的 LLVM/Binaryen 工具链（数十 MB），无法在客户端内毫秒级编译。<br>**2. 64 位指针膨胀（Wasm3）：** Wasm3 在编译期将字节码展开为 64 位函数指针流 `[IM3Operation(8B)][imm...]`，代码体积膨胀 2~4 倍易冲刷 L1 Cache，且需复杂的 `m3_code.c` 页边界跳转管理。 |
| **Nim / Zig / Nelua** | **编译后端过重：** 依赖 C 编译器或 LLVM 生成原生机器码，编译耗时以秒计，且产出的机器码无法在 iOS 客户端动态加载执行。 |

---

## 第二章：实现技术栈与极速分发内核（Implementation Stack）

### 2.1 混合工程架构：98% Rust Stable + 2% C99 `musttail` 内核（带降级保护）

*   **主体工程（Rust Stable）：** 负责词法/语法分析、类型检查、CFG 与 ARC 借用消除 Pass、SlotMap 句柄池、Bumpalo 帧内存池、标准库以及 Rust/Go FFI 导出。
*   **字节码分发内核（约 300 行 C99，`vm_dispatch.c`）：**
    *   **Why C99 Shim on Stable Rust？** 经实测，Rust Stable（至 1.100+）尚未稳定开放 `#![feature(explicit_tail_calls)]`（`become` 关键字，报 E0554）；而普通 `loop { match op { ... } }` 仅有一个集中式间接跳转点，CPU 分支目标缓冲器（BTB）失效率高达 50%~80%。Zig 虽能生成同样的尾调用，但为 300 行代码引入一个未到 1.0、`build.zig` API 频繁破坏性变更的额外编译器，构建与长期维护性价比极低；且 C 与 Zig 最终走同一个 LLVM `musttail` IR 通道，机器码无任何差异。
    *   **构建方式（`cc` crate）：** `build.rs` 调用 `cc` crate 自动探测系统 Clang / GCC 并编译 `vm_dispatch.c`，静态链接进 `lunaria-vm`。用户、Go 宿主工程、iOS Xcode 构建脚本与 GitHub Actions CI 均只需 `cargo build`，无需安装任何第三方语言工具链。
    *   **分发实现：** 利用 `__attribute__((musttail))`（Clang / GCC 15+）使每条指令末尾生成独立的硬件间接跳转（ARM64 `br x16` / x86_64 `jmp rax`），将解释器吞吐量推升至 **15%~30% C**。Wasm3 的 `d_m3OpSig` / `M3_MUSTTAIL` 平台探测宏与 Luau 的 `LUAU_INSN_A/B/C/D` 解码宏可从现成 C/C++ 源码近乎原样复刻。
    *   **Rust ↔ C 类型同步：** `VmContext`、`CallFrame` 等 `#[repr(C)]` 结构体由 `cbindgen` 生成 `vm_context.h` 供内核 `#include`，编译期杜绝字段偏移错位；LLDB / GDB / Xcode Instruments / `cargo flamegraph` 对 Rust↔C 混编的符号与 DWARF 行号支持最成熟。
    *   **平台降级与栈溢出保护（源自 `Wasm3 m3_config_platforms.h:93`）：** 在不支持 `musttail` 的旧编译器（如部分旧版 MSVC）上，自动回退至 Computed Goto（`&&label` 跳转表）或带调用深度上限（`MAX_CALL_DEPTH = 256`）的 Switch 循环，绝不发生静默原生栈溢出。

### 2.2 虚拟机核心上下文与“寄存器重锚定铁律”（`VmContext`）

吸取 `Luau lvmexecute.cpp:33-50` 的核心教训：**任何外部调用或内部函数调用都可能导致寄存器栈 `realloc` 或窗口移动，跨调用缓存裸指针必将导致悬垂指针崩溃！**

```rust
pub type HostFn = unsafe extern "C" fn(ctx: *mut VmContext, base_offset: u32) -> u32;

#[repr(C)]
pub struct CallFrame {
    pub func_id: u32,
    pub base_offset: u32,   // 仅保存相对 regs_base 的索引偏移，绝不存裸指针！
    pub saved_pc: u32,      // 相对 code_base 的指令索引
    pub ret_reg: u8,
}

#[repr(C)]
pub struct VmContext {
    pub code_base: *const u32,       // 32位紧凑字节码数组首地址
    pub pc_idx: u32,                 // 当前指令索引
    pub regs_base: *mut u64,         // 寄存器栈首地址（默认预分配 4096 槽位 = 32KB）
    pub regs_cap: u32,               // 寄存器栈总容量
    pub base_offset: u32,            // 当前活跃栈帧的滑动窗口偏移（base = regs_base + base_offset）
    pub fuel: i32,                   // 循环回边剩余燃料（每经过一次 JMP_BACK 扣 1）
    pub status: u32,                 // 0=OK, 1=YIELDED, 2=TRAP_FUEL, 3=TRAP_OOB, 4=TRAP_OOM
    pub host_fns: *const HostFn,     // O(1) 宿主函数表
    pub arc_heap: *mut ArcHeap,      // 非原子 u32 ARC 堆与 SlotMap 弱引用池
    pub frame_arena: *mut FrameArena,// 向下 Bump 的帧级线性内存池
}
```

**内核编写铁律（The Re-anchoring Rule）：**
在 C99 分发内核中，`pc`（`*const u32`）、`base`（`*mut u64`）和 `fuel`（`i32`）作为 `musttail` 函数的寄存器参数传递以驻留物理 CPU 寄存器；但**在每一条 `CALL`、`CALL_CLOSURE`、`CALL_INTERFACE`、`CALL_HOST` 指令执行前后**，必须执行保存与重锚定：

```c
// 调用前保存索引：
ctx->pc_idx = (uint32_t)(pc - ctx->code_base);
ctx->base_offset = (uint32_t)(base - ctx->regs_base);
uint32_t status = ctx->host_fns[fn_id](ctx, ctx->base_offset + call_reg_a);
if (M3_UNLIKELY(status != STATUS_OK)) return status; // 5ns 极速协程挂起 (Yield) 或 Trap
// 调用后强制重锚定（防止宿主回调或协程切换期间 regs_base 发生扩容搬家）：
base = ctx->regs_base + ctx->base_offset;
pc   = ctx->code_base + ctx->pc_idx;
```

---

## 第三章：类型系统、内存三驾马车与 Nim 级编译期 ARC 算法

### 3.1 定义时一锤定音：值类型（`struct`）vs 引用类型（`ref struct`）

彻底废除裸指针语法（无 `*T`、无 `&x`），在定义类型时锁定物理内存归属：
1.  **栈/内联纯值类型（Value Types）：** 基础数值、`struct`、代数枚举 `enum`、切片视图 `[]T`（16B: `{ptr, len}`）、短字符串 `str`（14B SSO）、资源/弱引用句柄 `RID` / `weak ?T`（8B `KeyData`）。永远分配在寄存器栈或直接按字节内联在父结构中，`#[repr(C)]` 严格对齐，**0 堆分配、0 ARC 开销**。
2.  **受管堆引用类型（Reference Types）：** `ref struct`、动态数组 `[..]T`、哈希表 `[K]V`、长字符串（`>14B`）、有捕获闭包。实体分配在非原子 ARC 堆或 `Frame Arena` 上。

### 3.2 编译期 ARC 算法：完整移植 Nim `injectdestructors.nim` 四大核心法则

根据对 Nim 编译器 `compiler/injectdestructors.nim` 的源码级剖析，Lunaria 之所以能消除 **70% 以上的引用计数操作**，并非仅靠 `let` 关键字本身，而是靠在 **AST $\rightarrow$ CFG（控制流图）** 上运行的四个精确的数据流重写规则（约 1500 行 Rust 代码，且在 Phase 1/2 中**不混入** Koka Perceus 复杂的 Reuse Analysis）：

#### 法则 1：首次写入免析构快路径（`nfFirstWrite` —— 源自 `injectdestructors.nim:331`）
在普通 ARC 赋值 `dest = src` 中，默认需生成 `RC_DEC(dest); dest = src` 以释放 `dest` 原先持有的旧对象。
*   **DFA 优化：** 编译器在 CFG 上追踪每个局部变量与字段的写入状态。若当前赋值是变量声明（`IsDecl`）、返回值槽位写入（`IsReturn`），或不在循环条件内的首次写入（`isFirstWrite(dest)`），编译器 100% 确知 `dest` 内无旧对象，直接发射单条 **`MOV dest, src`（`FastAsgn`）**，**彻底省去对旧值的 `RC_DEC` 与判空分支**！

#### 法则 2：60 行 CFG 后向可达性搜索与自动转 Move（`isLastReadImpl` —— 源自 `injectdestructors.nim:115-179`）
当变量 `z` 出现在赋值右侧 `x = z` 或作为参数传给消费函数 `consume(z)` 时，编译器判断此次读取是否为 `z` 在全生命周期中的**最后一次读取（Last Read）**：
*   **算法精确逻辑：**
    1. 构建当前函数作用域的线性化 CFG 节点数组 `g`（节点类型仅 5 种：`Use(var)`, `Def(var)`, `Goto(rel)`, `Fork(rel)`, `Loop(back_rel)`）。
    2. 从当前使用点 `pc = j + 1` 开始，利用工作栈 `pcs` 与已访问集合 `marked` 深度遍历所有可达路径（遇到 `Fork` 则将两个分支压栈；遇到 `Loop` 回边则跳回循环头重扫一次以确认循环下一轮是否还会读 `z`）。
    3. 在任一路径上：若先遇到对 `z`（或与 `z` 存在别名可能 `aliases != No`）的 **`Use`**，则立即返回 `false`（不是最后一次读取，必须生成 `RC_INC` 拷贝）；若先遇到对 `z` 的完整重新赋值 **`Def`** 或函数终点，则该分支安全。
*   **重写收益：** 一旦 `isLastReadImpl(z)` 返回 `true`，编译器直接将拷贝重写为 **所有权转移（Sink / Move）**：
    *   若 `z` 在所有分支上均死绝：直接 `MOV x, z`，**不生成 `RC_INC(z)`，且将 `z` 从作用域末尾的析构列表中直接划掉（省掉一对 `RC_INC` + `RC_DEC`）**！
    *   若 `z` 仅在某条条件分支内被 Move：生成 `MOV x, z; LOAD_IMM z, 0`（对应 Nim 的 `=wasMoved(z)` 将原寄存器置空，作用域末尾的 `RC_DEC` 遇到 `0` 自动跳过）。

#### 法则 3：不可变游标借用（`isCursor` —— 源自 `injectdestructors.nim:1490`）
*   对于 `let` 不可变局部变量或默认不可变的函数形参，若其仅用于读取字段或向下传递给非消费（Non-Sink）子函数，且在存活期内其源位置不会被覆盖，编译器将其标记为 **`Cursor`（借用游标）**。
*   对 `Cursor` 变量的赋值与传参**完全等同于裸指针位拷贝（`FastAsgn`）**，进入时不执行 `RC_INC`，离开作用域时**不注册到 `s.final` 析构列表（不执行 `RC_DEC`）**！

#### 法则 4：逆序作用域收尾与 `!T` 早退析构（`processScope` —— 源自 `injectdestructors.nim:733`）
*   每个词法作用域维护一个存活 ARC 变量栈 `s.final`。当作用域正常结束、或遇到 `return`、或遇到 `try expr` 错误早退分支时，编译器按**构造相反的顺序（Countdown 逆序）**发射 `RC_DEC` 指令序列。

### 3.3 `RID` 与 `weak ?T` 的位级统一：SlotMap 奇偶版本号机制

遵循 `slotmap/src/basic.rs:14-30` 与 `lib.rs:246-295` 的真实工业级实现，Lunaria **不维护笨重的外部哈希侧表**，而是将 **宿主美术资源句柄（`RID`）** 与 **ARC 弱引用（`weak ?T`）** 统一为同一个 300 行零依赖的 `SlotMap` 数据结构：

```rust
union SlotUnion<T> {
    value: ManuallyDrop<T>, // 占用时存放 *mut ObjHeader 或宿主资源指针
    next_free: u32,         // 空闲时存放 Free List 下一槽位索引
}

pub struct Slot<T> {
    u: SlotUnion<T>,
    pub version: u32,       // 核心机密：偶数 = 空闲槽位；奇数 = 占用槽位！
}

/// 装在 Lunaria 64位寄存器中的句柄编码（NonZeroU64）
/// 高 32 位为 version (奇数 >= 1)，低 32 位为 slot index
#[repr(transparent)]
pub struct HandleKey(pub NonZeroU64);
```

*   **为什么奇偶版本号极其精妙？**
    1. **分配槽位时：** `occupied_ver = slot.version | 1`（确保必为奇数），组合成 `u64` 句柄 `(u64::from(occupied_ver) << 32) | u64::from(idx)`。
    2. **当 ARC 对象 `rc == 0` 销毁或资源释放时：** 对象内存**当场 100% 释放回堆中**！同时仅需对关联槽位执行：`slot.version = slot.version.wrapping_add(1)`（奇数变为偶数！）并将 `idx` 头插回 `free_head`。
    3. **解包 `if weak_ref |val| then`（`WEAK_UPGRADE` 指令）时：**
       直接用低 32 位 `idx` 查数组，只需一次 32 位整数比较：`slots[idx].version == (key >> 32)`！若相等则对象存活并由 VM 同步执行临时 `rc += 1`；若对象已死（槽位变成偶数，或已被新对象复用变为 `version + 2`），比较直接失败！**耗时 1.2 纳秒，在单槽位 32 位奇数版本（$2^{31}$ 次复用）完整回绕前免疫 ABA 问题（完整回绕后旧句柄可能重新命中，须由上层生命周期保证不跨完整回绕期持有悬空句柄）！**
    4. **零开销空值表示：** 因为有效句柄的高 32 位恒为奇数（$\ge 1$），所以整颗 `u64` 永远非零！**寄存器值为 `0u64` 天然且唯一代表 `nil`（空引用）**！

### 3.4 `Frame Arena`：向下位与对齐与 POD 编译期铁律

遵循 `bumpalo/src/lib.rs:332-360` 的真实快路径设计：
*   **向下递减分配（Downward Bump）：** `FrameArena` 的分配指针 `ptr` 从 2MB Chunk 的末尾向头部移动。申请 `size` 字节（按 `align` 对齐，且 `align` 为 2 的幂）时，仅需 **2 条 CPU 算术指令（耗时 0.2 纳秒）**：

    ```rust
    let new_ptr = (self.ptr as usize).checked_sub(size)? & !(align - 1);
    if new_ptr < self.chunk_start as usize { return self.alloc_slow(size, align); }
    self.ptr = new_ptr as *mut u8;
    ```

*   **无析构重置与编译器 POD 铁律：**
    因为帧末调用 `frame_arena.reset()` 只是将 `self.ptr` 指回 Chunk 末尾，**绝不遍历调用任何析构函数**。因此，Lunaria 类型检查器强制实施一条静态铁律：
    > **Arena 类型隔离律：** 任何分配在 `Frame Arena` 上的类型（如 `ui.Node`、布局树、临时 Uniform 块），其字段**只允许包含纯值类型（数值、`struct`、`RID`、14B SSO 短字符串）或同样位于 `Frame Arena` 上的引用**；严禁持有普通 ARC 堆对象字段（如 `[..]T` 或 `[K]V`），且严禁将 Arena 引用赋值给持久化 `ref struct` 的字段！违者编译期直接报错！

---

## 第四章：语法规范、Odin 级单趟解析器与 Luau 级槽位分配

### 4.1 语法设计四铁律（Syntax Design Rules）与标准示例

Lunaria 的 `.luna` 源码语法严格遵循四条正交铁律，消除括号地狱并保证单趟无歧义解析：

1. **铁律 1（`end` 闭合一切块与声明，严禁 `{}`）：**
   * 所有类型定义（`struct`、`ref struct`、`enum`、`interface`）、函数（`fn name(...) -> Ret ... end`）、方法（`fn (recv: Type) name(...) -> Ret ... end`）、控制流（`if ... then ... else ... end`、`while ... do ... end`、`for x in xs do ... end`）、模式匹配（`match expr` 配合 `case .Variant => ...` / `case .Variant(x) => ...` 并以 `end` 闭合）以及错误处理块（`expr catch |err| do ... end`）一律严格使用 `end` 闭合，绝不使用 `{}`。
   * 单行注释统一使用 `--`。
   * 分支链一律使用 `elseif`：同一行的 `else if` 直接报 E1068（`use `elseif` instead of `else if` (or place `if` on a new line for a nested `if`)`）；若 `else` 之后换行再接 `if`，则解析为 `else` 分支内的嵌套 `if` 语句，内外层各自需要独立的 `end`。
2. **铁律 2（`{}` 仅用于纯数据构造）：**
   * 仅用于结构体字面量（如 `HaloUniforms{ time = panel.elapsed, center = Vec2{ x = 100.0, y = 200.0 } }`）与 `[K]V` 哈希表字面量。
3. **铁律 3（`[]` 仅用于连续数组/切片构造与容器类型声明）：**
   * 无尖括号容器类型：`[]T`（16B 安全切片视图）、`[..]T`（ARC 动态数组）、`[K]V`（ARC 字典）；配合 `?T`（编译期非空可选类型）与 `!T`（错误联合 `try / catch`）。
   * 数组/切片字面量构造：`let quick_tags: []str = ["cyber", "neon", "rain"]`。
4. **铁律 4（`()` 仅用于函数/组件调用与参数传递，尾随子树严格使用 `do ... end`）：**
   * 声明式树构建（A+B 融合）：组件专有参数放 `Comp(a = 1)`，支持前导点枚举简写（`.CloudPopup`、`.Cover`、`.Idle`），通用布局/渲染/事件修饰符走链式 `inline` 方法（如 `.size(w, h).pad(16).shader(panel.halo_shader, uniforms)`），子节点直接跟在无闭包的尾随 `do ... end` 上下文块中（编译为 `CTX_PUSH` / `CTX_POP`）。

标准 `.luna` 语法示例：

```luna
-- 规则 1：类型定义以 end 闭合，注释使用 --
struct HaloUniforms
    time: f32
    center: Vec2
end

enum LoadState
    Idle
    Loading(f32)
    Ready(RID)
end

-- 规则 1/2/3/4 综合示例：方法定义、纯数据构造、数组字面量、match/catch 与声明式 do ... end 子树
fn (panel: SandboxPanel) view(dt: f32) -> !ui.SlotNode
    let quick_tags: []str = ["cyber", "neon", "rain"]
    let uniforms = HaloUniforms{
        time = panel.elapsed + dt,
        center = Vec2{ x = 100.0, y = 200.0 },
    }

    let badge = panel.load_badge() catch |err| do
        return ui.Text(err.message)
    end

    return ui.Portal(mode = .CloudPopup).shader(panel.halo_shader, uniforms) do
        match panel.state
            case .Idle => ui.Text("Idle")
            case .Loading(p) => ui.Spinner(progress = p)
            case .Ready(tex) => ui.Image(tex, fit = .Cover)
        end

        ui.Row(gap = 8.0) do
            for tag in quick_tags do
                ui.Chip(tag)
            end
            badge
        end
    end
end
```

### 4.2 毫秒级单趟前端实现：移植 Odin 解析器与文件级 AST Arena

参考 `Odin src/odin_parser.cpp:4244` 与 `odin_tokenizer.cpp:160`：
1.  **零分配词法分析与 `u32` 字符串驻留：**
    Lexer 直接在源码 `&[u8]` 切片上游走，不生成中间 `Vec<Token>` 数组；所有标识符通过 `lasso` / 自定义哈希表驻留为 32 位 `Symbol(u32)`，后续所有名字比对与类型查找全部退化为单周期的 `u32 == u32`。
2.  **带 `lhs` 标志的运算符优先级递归（无表驱动，无回溯）：**

    ```rust
    fn parse_binary_expr(&mut self, allow_struct_lit: bool, min_prec: i32) -> AstId {
        let mut lhs = self.parse_unary_expr(allow_struct_lit);
        loop {
            let op = self.curr_token.kind;
            let prec = op.precedence();
            if prec < min_prec { break; }
            self.advance();
            // 左结合传入 prec + 1，且右侧禁止裸结构体字面量消解歧义
            let rhs = self.parse_binary_expr(false, prec + 1);
            lhs = self.ast_arena.alloc(AstNode::Binary { op, lhs, rhs });
        }
        lhs
    }
    ```

3.  **文件级扁平 AST Arena：** 所有 AST 节点存入连续数组 `Vec<AstNode>`，用 32 位索引 `AstId(u32)` 代替 `Box<AstNode>` 指针（节点体积减半，Cache 极度友好）；编译结束整个 `Vec` 一次性丢弃，**0 次单独 `free` 调用**。

### 4.3 寄存器槽位分配器：移植 Luau `RegScope` 模型（源自 `Luau Compiler.cpp:5400-5949`）

彻底放弃耗时的图着色与全局线性扫描，采用 Luau 经过亿级验证的 **$O(N)$ 栈式槽位分配算法**（仅需 120 行 Rust 代码）：

```rust
pub struct RegAllocator {
    pub reg_top: u8,               // 当前栈帧已分配的最高寄存器水位
    pub max_stack_size: u8,        // 记录该函数历史最高水位（写入 Function Header）
    pub free_local_regs: Vec<u8>,  // 已死局部变量归还的空闲槽位（保持升序排列）
}
```

1.  **临时表达式分配与回卷（RAII `RegScope`）：**
    进入任何子表达式计算前，记录 `old_top = alloc.reg_top`；申请临时寄存器直接 `reg_top += count`；该条语句字节码发射完毕后，`RegScope` 结束，直接将 `reg_top = old_top` 瞬间回卷！
2.  **局部变量槽位尾部优先复用（`tryReuseLocalReg`）：**
    当一个局部变量经过第三章的 `isLastReadImpl` 确认生命周期终结时，将其寄存器号按**升序**插入 `free_local_regs`。下次声明新局部变量时，优先从 `free_local_regs.pop()`（即**取最高寄存器号，最靠近 `reg_top`**）复用槽位，从而最大限度压缩函数的 `max_stack_size`！
    *(注：Luau 中 780 行的 `BytecodeSlotAllocation.h` 块内区间合并 Pass 留作 Phase 3 可选优化，Phase 1 直接靠 `RegScope` 即可达到极高寄存器密度)*。

---

## 第五章：32 位定长字节码 ISA 与无栈协程

### 5.1 统一指令编码（源自 `Luau Bytecode.h:514-525`）

每条指令固定 32 位（`u32`），解码仅需单周期移位：
*   **`ABC` 格式：** `[ C: u8 (24..31) ][ B: u8 (16..23) ][ A: u8 (8..15) ][ Op: u8 (0..7) ]`
*   **`AD` 格式：** `[ D: i16/u16 (16..31) ][ A: u8 (8..15) ][ Op: u8 (0..7) ]`
*   **`E` 格式：** `[ E: i24 有符号跳转偏移 (8..31) ][ Op: u8 (0..7) ]`
    *   *工程优化：* 所有无条件跳转 `JMP` 统一使用 24 位有符号偏移（支持 $\pm 838$ 万条指令跨度），彻底省去 Luau 中 16 位跳转溢出时需要将指令提升为 `JUMPX` 并整体搬移字节码的复杂回填逻辑！

### 5.2 资源配额、`.lbc` 完整性校验与信任模型

综合 `Luau` 的中断检查位点与 `Wasm3` 的寄存器传参，Lunaria 采用确定性资源配额与 `.lbc` 完整性校验：
*   **实测加权 `u64` 燃料熔断（`initial_fuel` / `max_fuel`）：** `fuel` 全链路采用 `u64`；`lunac run` 默认 `u64::MAX`（除非显式传入 `--fuel <n>`），宿主嵌入默认 `VmConfig::default().initial_fuel = 1_000_000`。顺序基本块内 **0 燃料扣减指令**：循环回边（`OP_JMP_BACK`、`OP_LOOP_IF_*`）按解码出的循环体指令数一次性扣减（每条简单 ALU 折合 1 fuel），调用与重操作按 Release 实测 `ns/op` 归一化权重扣减（耗尽返回 `STATUS_TRAP_FUEL`）：

| 操作类别 | Release 实测中位数 (ns/op) | 归一化 Fuel 权重 |
| :--- | ---: | ---: |
| 简单 ALU / 寄存器 / 分支 | 1.23 ns | `1`（在循环回边按循环体指令数聚合扣减） |
| `OP_CALL` (+ `OP_RET`) | 4.30 ns | `4` |
| `OP_MAP_GET` | 4.93 ns | `4` |
| `OP_CALL_HOST` | 7.13 ns | `6` |
| `OP_ARC_ALLOC` | 20.82 ns | `17` |
| `OP_MAP_NEW` | 21.09 ns | `17` |
| `OP_MAP_INSERT` | 24.12 ns | `20` |
| `OP_STR_SLICE` | 26.25 ns | `21` |
| `OP_STR_CONCAT` | 66.01 ns | `54` |
| `OP_FMT_FINISH` | 80.48 ns | `65` |
*   **内存上限（`VmConfig`）：** `VmConfig` 强制实施 `max_heap_bytes`（ARC 堆上限，默认 64 MiB）、`arena_max_bytes`（FrameArena 上限，默认 64 MiB）、`regs_cap` 与 `MAX_CALL_DEPTH`；超限时返回 `STATUS_TRAP_OOM` 或 `STATUS_TRAP_OOB`。
*   **`.lbc` v2 二进制格式、可选 `DebugInfo` 与 CRC32 校验：** `.lbc`（`LBC_VERSION = 2`）头部包含 `LBC_MAGIC`（`"LUNA"`）、版本号与标志位（`LBC_FLAG_HAS_HOST_IMPORTS` 指示 `host_imports` 符号表，`LBC_FLAG_HAS_DEBUG_INFO` 指示可选的 `DebugInfo` 段）。`DebugInfo` 仅存储相对文件路径、模块限定函数名以及 ULEB128 + zigzag RLE/delta 压缩的 PC-to-line 行号表；使用 `lunac build --strip` 时该段完全省略（0 额外字节）。文件末尾统一附加 4 字节 **IEEE 802.3 CRC32** 校验和，由 `Module::decode` 在加载前强制校验。
*   **零热路径开销的运行期调用栈回溯与 CLI 诊断：** 仅在冷路径 Trap 退出时同步调用帧与故障 PC（热路径 0 额外指令），通过 `Vm::stack_trace()` 返回 `StackTrace`（`Vec<StackFrame>`），`HotReloadRuntime` 在 `status != VmStatus::Ok` 时填充 `ExecutionResult.stack_trace`。`lunac build`/`lunac run` 默认输出带源码片段与 `^~~~` 标记的人类可读诊断与栈追踪（含 `DebugInfo` 时显示 `at mod.fn (file:line)`，strip 后显示 `at fn#N (+0xXXXX)`），并保留 `--json` 输出紧凑 JSON（含结构化 `frames`）。
*   **当前信任模型边界：** 当前版本**未实现**运行时 `Capability::Sandbox` 隔离层，也**未实现**独立的字节码验证器（Bytecode Verifier）；`.lbc` 字节码默认假定由受信任的 `lunaria-compiler` 管线生成。编译期静态守卫支持 `@no_alloc`、`@readonly_append`、`@transactional` 与 FrameArena POD 隔离律。

---

## 第六章：双宿主（Rust / Go）零拷贝绑定、Bytemuck 安全与 Shader 打包

### 6.1 `bytemuck::Pod` 安全约束与显式 Padding 生成（源自 `bytemuck/src/pod.rs:13-32`）

要让 Lunaria 的值类型数组 `[..]MyStruct` 或切片 `[]MyStruct` 能在 Rust 宿主中直接通过 `bytemuck::cast_slice` 零拷贝强转为宿主切片或 GPU 缓冲区，必须满足 `bytemuck::NoUninit + AnyBitPattern` 的三条硬约束：
1.  **消除隐式未初始化 Padding：**
    若脚本定义：
    ```luna
    struct Item
        flag: u8
        val: f32
    end
    ```
    C ABI 会在 `flag` 与 `val` 之间留下 3 字节未初始化空洞（违反 `NoUninit`，在 Rust 中强转为 `&[u8]` 属于 UB）。
    *   **编译器修正：** `lunac` 在计算 `Struct Layout Schema` 时，自动识别所有对齐空洞，并在生成的 C/Rust 绑定头文件及字节码初始化指令中，**强制将所有空洞填补为显式归零的 `_padN: [u8; K]` 字段**（同时在 VM 栈/堆分配结构体时默认按 64 位整字清零）。
2.  **编译期布局双重断言：**
    编译器导出给 Rust 宿主的绑定代码自动附带静态断言：`const _: () = assert!(core::mem::size_of::<Item>() == SCHEMA_ITEM_SIZE && core::mem::align_of::<Item>() == SCHEMA_ITEM_ALIGN);`。

### 6.2 SkSL / GPU Uniform 的 40 行槽位打包校验器（源自 `Makepad uniform_packing.rs:14-40`）

当脚本将纯值类型 `struct GlowUniforms` 传给 `.shader(glow_shader, uniforms)` 时，GPU 着色器（特别是 iOS 的 Metal 与 Vulkan/OpenGL 的 `Std140` 布局）对 `vec3` 和跨 16 字节边界有特殊的对齐要求。
Lunaria 编译器直接内置 Makepad 的 40 行 `UniformPacking::place` 算法：

```rust
#[derive(Copy, Clone)]
pub enum PackingRule { TightC, Metal, Std140 }

pub fn place_uniform_slot(rule: PackingRule, cursor: &mut usize, float_slots: usize) -> usize {
    // Metal 中 3-float (vec3) 实际占用 4 个 float 槽位 (16 bytes)
    let size = if matches!(rule, PackingRule::Metal) && float_slots == 3 { 4 } else { float_slots };
    let align = match rule {
        PackingRule::TightC => 1,
        PackingRule::Std140 | PackingRule::Metal => match size { 1 => 1, 2 => 2, _ => 4 },
    };
    if *cursor % align != 0 {
        *cursor += align - (*cursor % align);
    }
    let offset = *cursor;
    *cursor += size;
    offset
}
```

在加载或动态编译 SkSL `SkRuntimeEffect` 时，宿主用此函数校验脚本 `struct` 的 `Struct Layout Schema` 偏移量与 Skia `effect->uniforms()` 反射出的偏移量是否 100% 吻合：若吻合，渲染时直接一条 `memcpy` 将栈内存拍入 `RenderCommandBuffer`（耗时 **0.5ns**）！

### 6.3 扁平化 `LunariaUiStyle` 与 Taffy 布局桥接（源自 `Taffy style/mod.rs:709`）

由于 `taffy::Style` 含有 Rust 泛型参数与 Niche 压缩枚举，并非 C ABI 兼容的 POD 类型：
*   Lunaria 在 `std.ui` 与宿主之间定义固定 **64 字节、100% POD 的 `#[repr(C)] pub struct LunariaUiStyle`**（包含扁平的 `display: u8, position: u8, flex_dir: u8, align_items: u8, size: [f32; 2], min_size: [f32; 2], padding: [f32; 4], margin: [f32; 4], gap: [f32; 2]`）。
*   脚本在 `Frame Arena` 上以 0.2ns 极速构建并链式修改 `LunariaUiStyle`；每帧末尾宿主在 Rust 层用 20 行内联转换代码将其喂给 `taffy.compute_layout()`，并将算出的 `{ x, y, w, h }` 直接写回 `Frame Arena` 节点供 Skia 消费。

### 6.4 Go 宿主单向零拷贝铁律（源自 `wasmtime-go memory.go:52-71`）

严格遵循 `cgo` 指针传递规则（禁止 Go 堆指针存入 C/Rust 内存）：
1.  **内存所有权永远在 Rust (`lunaria-vm`) 侧：** 无论是 `Frame Arena` 中的 `RenderCommandBuffer` 还是 ARC 堆上的 `[..]Record` 数组，全部由 Rust 侧分配固定物理地址。
2.  **Go 侧零拷贝视图：** Go 宿主通过 `C.lunaria_arena_data(vm)` 与 `C.lunaria_arena_len(vm)` 获取裸指针与长度，使用 `unsafe.Slice((*byte)(ptr), len)` 瞬间包装为 Go 切片，并配合 `runtime.KeepAlive(vm)` 续命。
3.  **Go $\rightarrow$ Lunaria 写入路径：** Go 宿主绝不把 `make([]byte)` 的指针传给 VM；而是先调用 `ptr := C.lunaria_alloc_slice(vm, type_id, count)` 让 VM 划出内存，再在 Go 侧用 `unsafe.Slice` 原地填入 SQLite/网络数据！

---

## 第七章：模块系统、宿主绑定与标准库架构

### 7.1 已实现的模块系统、字符串与单 `.lbc` 链接

*   **多文件相对 `import` 与可见性：** `lunaria-compiler` 的模块解析器（`compile_file`）支持从导入文件所在目录解析相对 `.luna` 模块（如 `import helper`、`import sub.mod`），强制执行跨模块 `pub` 可见性（`pub fn`、`pub struct`、`pub const`），支持 `expr as T` 显式标量类型转换，以及缺失文件与循环导入诊断。
*   **内建 `std.*` 命名空间：** 支持 `import std.math`、`import std.io` 与 `import std.fs`（原假 `std.ui`/`std.fs` 占位桩已移除），编译期直接绑定至宿主符号。
*   **单 `.lbc` 链接：** `lunac build` 与 `lunac run` 将所有可达的用户模块通过单一 SSA IR 管线统一降级并链接为单个 `.lbc` `Module`（函数名按模块命名空间修饰以防冲突）。
*   **字符串（`str`）ARC 与编译期 `f"..."` 格式化：**
    *   2 槽位 `LunaStr`（$\le 14$ 字节内联 SSO；$>14$ 字节堆字符串通过 SSO 安全的 `StrRetain`/`StrRelease` 指令进行 ARC 回收）。
    *   核心字符串操作：`s.len()` / `s.len`（字节长度 `i64`）、`a + b` 拼接、`s.slice(start, end)` UTF-8 边界安全切片。
    *   编译期 `f"..."` 格式化字符串（普通 `"..."` 保持纯字面量）：支持 `{{`/`}}` 转义、任意内联 `{expr}` 及编译期类型校验的 `{expr:spec}`（宽度、填充/对齐 `<`/`>`/`^`、补零 `0`、浮点精度 `.N`、整数进制 `x`/`X`/`b`/`o`、替代形式 `#`），降级为单缓冲构建指令序列（`FmtNew`/`FmtPush`/`FmtFinish`），零运行期格式串解析开销。

### 7.2 已实现的 `.luna` 标准库与 `@host fn` 宿主嵌入 API

*   **`std.math`（无类型后缀；`abs`/`min`/`max`/`clamp` 编译期静态分发 `i64`/`f64`）：**
    *   `pub struct Vec2 { x: f32, y: f32 }`
    *   `abs(x: i64 | f64)`、`min(a, b)`、`max(a, b)`、`clamp(x, lo, hi)`
    *   `sqrt(x: f64) -> f64`、`sin`、`cos`、`tan`、`floor`、`ceil`、`pow(x: f64, y: f64) -> f64`
*   **`std.io`（编译期静态类型分发至内部 `std.io.__print_*` / `std.io.__println_*` 宿主符号）：**
    *   `pub fn print(v: <任意标量> | str)`
    *   `pub fn println()` / `pub fn println(v: <任意标量> | str)`
*   **`std.fs`（基于宿主注入的 `VfsBackend` —— `MemoryVfs` / `LocalFsVfs`，通过 `lunaria_stdlib::register_fs` 注册）：**
    *   `pub fn read_text(path: str) -> str`
    *   `pub fn write_text(path: str, data: str) -> bool`
    *   `pub fn exists(path: str) -> bool`
*   **自定义宿主函数（`@host fn`）：**
    *   在 `.luna` 中声明 `@host fn name(params...) -> Ret`，编译器在声明处校验参数与返回值类型（支持标量、`bool`、`void` 与 2 槽位 `str`），直接降级为 `OP_CALL_HOST` 并写入 `.lbc` 的 `host_imports` 表。
*   **Rust 宿主嵌入接口：**
    *   `lunaria_vm::HostRegistry`（`register` / `register_raw`）与类型安全的 `HostCall`（`arg_i64`、`arg_f64`、`arg_str`、`ret_i64`、`ret_f64`、`ret_bool`、`ret_str`），通过 `Vm::bind_hosts(&registry)` 绑定。
    *   `lunaria_stdlib::register_stdlib(&mut registry)` 注册 `std.math` 与 `std.io`；`lunaria_stdlib::register_fs(&mut registry, vfs)` 注册 `std.fs`。
    *   `lunaria_stdlib::runtime::HotReloadRuntime::with_stdlib(compiler)`（及 `lunaria_cli::new_hot_reload_runtime()`）提供预装标准库与 `register_host_fn` 的热编译运行闭环。

### 7.3 规划中模块（Planned Roadmap）

`crates/lunaria-stdlib` 当前聚焦于实际接入的 `vfs.rs`（`VfsBackend`、`MemoryVfs`、`LocalFsVfs`、`VfsError`）、`host.rs`、`math.rs` 与 `runtime.rs`（早期的未调用纯 Rust 占位模块 `bytes.rs`/`ui.rs`/`data.rs`/`gfx.rs` 已清理）。以下高层 `.luna` 脚本侧 API 属于**后续路线图规划**：

1.  **`std.math` 扩展 & `std.bytes`（规划中）：** `Vec3/4`、`Rect`、`Mat4`、`Spring2D` 二阶弹簧阻尼求解器，以及基于 `bytemuck` 校验的 `bytes.cast_struct(T, slice)`。
2.  **`std.ui`（规划中）：** 基于 `CTX_PUSH / CTX_POP` 与 `Frame Arena` 的完整声明式组件树、`ui.match_lod` 语义缩放路由与 `ui.Portal` Z 轴叠加层。
3.  **`std.gfx`（规划中）：** Skia `RenderCommandBuffer` 帧级批量录制、基于 `SlotMap` `RID` 的非阻塞纹理加载与 SkSL 动态着色器直通。
4.  **`std.data`（规划中）：** SQLite / 图拓扑 / 向量检索零拷贝填充、`db.roll_cold_cluster` 与 `data.Delta<T>` / `data.Timeline` MVCC 分枝历史。
5.  **`std.runtime`（部分已实现）：** `HotReloadRuntime::compile_module`（输出紧凑 JSON 诊断）及 `@no_alloc` / `@readonly_append` / `@transactional` 静态守卫已实现；完整端侧 AI 插件隔离与 `@sandbox` 仍为规划项。

---

## 第八章：当前工作区架构与 Crate 拓扑

当前仓库包含 **7 个 Workspace Crate**（原白皮书草案中设想的独立 `lunaria-arc` 与旧 `codegen/` 路径已合并/移除，统一收口到 `lunaria-compiler` 的单一 SSA IR 管线中）：

| Crate 名称 | 职责与核心实现 |
| :--- | :--- |
| **`lunaria-handles`** | 零外部依赖：`HandleKey` / `SlotMap<T>`（奇偶版本号 `RID` / `weak ?T`）+ 向下对齐 `FrameArena` |
| **`lunaria-vm`** | 32 位定长寄存器 VM、C99 `musttail` 分发内核（`cc` 编译）、非原子 `ArcHeap`、`.lbc` 编解码（含 `host_imports` 与 CRC32）、`HostRegistry` / `HostCall` |
| **`lunaria-syntax`** | 零分配词法分析器、Odin 风格单趟解析器、扁平 AST Arena 与紧凑 JSON 诊断 |
| **`lunaria-compiler`** | 多文件 `resolver`、类型与能力检查器（`checker/`）、单一 SSA IR 管线（`ir/{mod,module,lower,opt,regalloc,emit}.rs`）与统一 ARC 消除/释放 |
| **`lunaria-ffi`** | `bytemuck::Pod` `StructLayoutSchema`、GPU `UniformPacking`（`TightC`/`Metal`/`Std140`）、64B POD `LunariaUiStyle` + `taffy` 布局桥接、`extern "C"` 导出 |
| **`lunaria-stdlib`** | `host.rs`（`std.math` / `std.io` / `std.fs` 宿主绑定）、`vfs.rs`（`VfsBackend` / `MemoryVfs` / `LocalFsVfs` / `VfsError`）、`math.rs` 与 `runtime.rs`（`HotReloadRuntime`） |
| **`lunaria-cli`** | `lunac` 命令行工具（`lunac build`、`lunac run`）与 `LunariaCompiler` 热编译适配 |
