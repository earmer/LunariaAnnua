# Lunaria Architecture Boundaries — What Core Must Own vs. Reject (UI & Anti-Greenspun Manifesto)

> **状态：** Concept / Architectural Decision Record (ADR)
> **关联文档：** [`SYNTAX_V2_CONCEPT.md`](./SYNTAX_V2_CONCEPT.md) | [`SPECIFICATION.md`](./SPECIFICATION.md) | [`CORE_SEMANTICS.md`](./CORE_SEMANTICS.md)
> **核心命题：** 在追求 **120 FPS（GPUI 级性能）**、**端侧 0.5ms 热编译** 与 **AI Agent 零样本生成** 的前提下，作为编程语言与虚拟机的 Lunaria **究竟管到哪一层为止**？又如何打破 **格林斯潘第十定律（Greenspun's Tenth Rule —— “每个复杂程序最后都会长出一个蹩脚的慢速 Lisp”）**？

---

## 1. 顶层边界裁决：三层彻底解耦（The 3-Tier Separation）

历史上“语言内置 UI”的失败案例（Flash/ActionScript、老旧 QML、或把具体控件塞进语言标准库）皆死于**边界粘连**：管太多，语言与某一代渲染器及审美绑死；管太少，脚本与宿主每帧发生数千次跨界 FFI 调用，性能崩盘。

Lunaria 确立严格的 **三层物理隔离边界**：

| 层级 | 归属载体 | **必须管什么（Owns）** | **坚决不管什么（Never Owns）** |
| :--- | :--- | :--- | :--- |
| **Tier 0：语言与 VM 内核**<br>(`lunaria-syntax`, `compiler`, `vm`, `handles` 及 `ffi` 中的 Pod/Schema 核心) | 语言本体规范 | 值/引用物理分离、编译期 ARC、`FrameArena` 生命周期安全、`@pod` 内存对齐协议、**通用声明式树构建机制（隐式上下文 + 尾随 `{}`）**、闭包与代数数据类型 | **0 行 UI / 图形代码**。不认识 `Row`、`Button`、`Color`、Taffy、Skia 或像素；无头 `lunac run` 是 100% 纯净的通用字节码语言 |
| **Tier 1：无头图形与布局宿主桥**<br>(独立可选包，如 `lunaria-host-gfx`) | 宿主应用按需挂载的原生桥接层 | **只干脚本干不了的系统脏活**：VSync 帧驱动、系统字体测量与字形缓存（Text Shaping Cache）、持久化 Taffy 增量布局、Hitbox 命中测试、批量消费 `FrameArena` 二进制绘制流并提交 GPU（Skia / wgpu） | **零审美偏见、零组件定义、零状态框架**。不定义按钮圆角、弹窗动画、主题色或路由；甚至可被替换为 iOS `UIKit` 原生桥接包 |
| **Tier 2：UI 框架、Canvas DSL 与设计系统**<br>(`luna_ui` / 业务组件库) | **100% 纯 `.luna` 源码编写** | 组件封装（`Button`、`Portal`、`VirtualList`）、2D `Spring` 物理过渡、局部状态封装、业务交互范式 | 无需编写任何 Rust / C / Go 代码；AI Agent 可在端侧直接阅读、组合甚至现场热编译改写任意组件 |

> **自举试金石：** 如果不能用 100% 纯 `.luna` 代码在 Tier 1 之上写出跑满 120 FPS 的按钮、自由缩放沙盘和虚拟列表，说明 Tier 0/1 漏了底层原语；一旦能写出来，绝不把任何一个具体 UI 组件下沉进编译器或 Rust 核心库（当前 `lunaria-ffi` 中的 `taffy` 依赖后续也应剥离至独立的 `lunaria-host-gfx`）。

---

## 2. 破除“Lisp 谶语”（Anti-Greenspun Strategy）

> **格林斯潘第十定律：** 任何足够复杂的静态程序，最终都会被迫内嵌一个临时拼凑、充满 Bug 且慢得要死的半套 Lisp（例如当代前端在 TS/React 之上又套娃一层 JSON Schema 动态表达式解释器或复杂模板宏）。

1. **认清生态位——Lunaria 本身就是宿主（Rust/Go）的那个“好 Lisp”：**
   因为 Rust / Go / Swift AOT 在 iOS 与客户端发版后无法在端侧动态生成机器码，才需要 Lunaria。而 Lunaria 自身具备 **0.5ms 端侧单趟编译 + 燃料沙箱 + 热替换**，因此**在 Lunaria 之上严禁再发明任何 JSON 动态逻辑 DSL、XML/Vue 模板语言或运行时 `eval`**——任何动态界面与动态规则，一律直接生成并热编译强类型 `.luna` 源码！
2. **正面替代 Lisp 的三大诱惑：**
   人们滑向 Lisp 无非馋三样东西：**同像性（代码即数据树）**、**宏（消灭样板代码）**、**异构树与高阶组合**。Lunaria 在不引入动态类型和宏泥潭的前提下，用 **4 个受控、极低成本的静态机制** 正面满足全部需求。

---

## 3. 语言内核在成本边界内“必须管死”的 4 件事（Practical Core Budget）

以下 4 项能力总计仅需 **约 2000~2500 行编译器前端代码**，**VM 内核几乎零膨胀**，单趟编译耗时增量 **< 0.15ms**，即可彻底撑起 SwiftUI 级声明式 DSL 与复杂业务建模：

### 3.1 隐式上下文传参（`using` Context + 尾随 `{}` 解糖）—— 顶替宏与专用 UI 字节码

无需像老白皮书那样在 VM 里硬编码 `CTX_PUSH` / `CTX_POP` 专用字节码，也无需抄 Swift 极其烧编译时间的 `@resultBuilder` 泛型体操。只需在编译器引入 **静态隐式上下文参数（`using`）**：

```swift
// 【库作者：纯 .luna 编写 UI / Canvas / HTML / 测试 DSL】
pub fn Row(using tree: UiTree, gap: f32 = 0.0, body: fn(using UiTree)) {
    let id = tree.begin_box(flex_dir: .Row, gap: gap)
    body() // 编译器自动将当前作用域活跃的 `tree` 作为隐式参数传入！
    tree.end_box(id)
}

pub fn Chip(using tree: UiTree, text: str) {
    tree.text_leaf(text)
}

// 【业务与 AI Agent：零样板噪音，体验与原生内置 UI 语法无异】
pub fn render_tags(using tree: UiTree, tags: [str]) {
    Row(gap: 8.0) {
        for tag in tags {
            Chip(tag) // 自动解糖为 Chip(tree, tag)
        }
    }
}
```

* **工程账单：** VM **0 行改动**（字节码层就是最普通的第 0 号寄存器传参！）；TypeChecker 仅需在词法作用域栈记录活跃的 `using Type` 绑定并在调用处自动补全（**~250 行 Rust**）。同一机制通杀 UI 树、Skia `Canvas` 绘制流、HTML 构建器与单元测试 DSL。

### 3.2 受限一等闭包（`noescape` 栈内联 + ARC 逃逸闭包）—— 顶替字符串事件表

* **不逃逸尾随块（`noescape`，如 `Row { ... }`、`Canvas { pass, rect in ... }`）：** 编译期静态识别立即调用的块参数，直接内联或共享当前栈帧基址，**0 堆分配、0 ARC 开销**。
* **无捕获函数值：** 寄存器内直接编码 `(fn_id: u32, 0)`，**0 堆分配**。
* **逃逸捕获闭包（如 `on_click { self.count += 1 }`）：** 编译器自动合成匿名环境 `class`，直接复用现有非原子 `ArcHeap` 与编译期 ARC 生命周期管理。
* **工程账单：** 编译器约 **600 行 Rust**，VM 仅需 **1 条 `OP_CALL_CLOSURE` 指令（~30 行 C99）**。

### 3.3 代数数据类型（带载荷 `enum` + 表达式级 `match`）—— 顶替 `Any` 与胖结构体

* 纯值载荷枚举直接按 `[tag: i64][max_payload_slots...]` 扁平铺在寄存器栈上（0 堆分配）；含 ARC 引用载荷的分支由编译器自动生成按 `tag` 分发的析构释放块。
* `if` 与 `match` 既是语句也是表达式，配合编译期穷尽性检查（Exhaustiveness Check），让 UI 状态机、输入事件分发与 AST 处理彻底告别空字段胖结构体。
* **工程账单：** 编译器 Checker + SSA Lowering 约 **800~1000 行 Rust**，VM **0 新增指令**。

### 3.4 极简内置编译器属性（Built-in `@pod` / `@arena`，不开用户宏）—— 顶替反射与元编程

拒绝开放用户自定义宏，仅由编译器内置硬编码 3 个极速静态检查与合成能力：
1. **`@pod struct`**：编译期强制纯值无引用字段，自动插入显式归零 `_pad` 并导出 `StructLayoutSchema` 与 `UniformPacking`（`TightC`/`Metal`/`Std140`），确保宿主与 GPU Shader 一条 `memcpy` 直通（`lunaria-ffi` 已实现核心逻辑）。
2. **`@arena class` / `@arena struct`**：编译期强制 POD 隔离律（禁含普通 ARC 堆引用字段，禁逃逸至持久化 `class`），每帧 `FrameArena::reset()` O(1) 清零且绝不泄漏。
3. **编译期静态类型分发的序列化内建（后续规划，如 `json.encode` / `json.decode<T>`）**：像 `std.io.print` 和 `f"..."` 一样在编译期按静态类型直接展开为 Builder 指令，**0 运行时反射表**。

---

## 4. 语言内核“坚决不管 / 砍死”的 4 个无底洞（Explicit Non-Goals）

为了死守 **0.5ms 热编译** 与 **极简代码库**，以下特性永久列入黑名单：

1. **坚决不做用户自定义宏（Macros）、模板预处理器与运行时 `eval` / 动态反射。**
2. **坚决不做重型泛型约束系统（无 Rust 式 Trait Bounds / Associated Types / HKT）：**
   基础容器（`[T]`、`[K: V]`、`Slice<T>`、`T?`）由编译器直接内建；业务多态通过 **代数 `enum` + 闭包函数字段 + 轻量扁平 `interface`（vtable 胖指针）** 解决。
3. **坚决不在语言/VM 内置响应式运行时（无 VDOM Diff、无 Proxy 依赖追踪图）：**
   UI 刷新采用最透明的 **Zed GPUI 式混合帧模型**（持久化 `Entity/class` 存状态 + 每帧往 `FrameArena` 线性平铺视图图元）。需要细粒度 `Signal<T>` 时，在纯 `.luna` 层用百行代码实现即可。
4. **坚决不在标准库塞重型 3D 游戏引擎或模拟浏览器状态机 Canvas：**
   - **2D/2.5D 与自定义 Shader**：参考 **Zed GPUI + Makepad + Flutter `CustomPainter`**——UI 树节点支持 `Mat4` 2.5D 透视变换与 `.shader(rid, pod_uniforms)`（推荐 SkSL 跨平台直通）；`Canvas` 是参与布局的普通节点，回调接收强类型纯值绘制通道，直接往 `FrameArena` 追加二进制命令缓冲（**零单节点 `@host fn` 跨界调用税**）。
   - **真 3D 渲染**：由宿主侧（如 `wgpu`）按需渲染至纹理句柄 `RID`，在 UI 中作为普通 `Image(tex_rid)` 零拷贝合成，绝不污染语言核心。
   - **跨平台原生 UI**：不搞“一套代码自动映射多端 OS 原生控件树”的伪同构幻想；坚持 **“95% GPU 120Hz 自绘 + 5% 系统原生外壳（窗口/菜单/IME/无障碍）”**，若特定场景需操控 iOS 原生控件，作为独立平台宿主绑定包（如 `plat.uikit`）存在。

---

## 5. 120 FPS（8.33ms 帧预算）数据流全景图

把职责切干净后，一帧 120Hz 渲染在 Lunaria + 图形宿主之间的真实物理路径极其短促：

```text
[VSync / 输入事件唤醒]
   │
   ▼
1. Host 重置 FrameArena (O(1) 指针归位，0 析构遍历)
   │
   ▼  (整帧仅 1 次 VM 入口调用！)
2. Lunaria VM 执行 `app.view(using frame_tree, dt)`
   ├─ 纯 `.luna` 组件通过 `using` 上下文顺序往 FrameArena 连续数组写入：
   │   • 64B POD `LunariaUiStyle` + `parent_idx`
   │   • 强类型图元指令（Quad / Text / Image RID / Canvas Path / Pod Shader Uniforms）
   ├─ 未脏的持久化子树直接发射 `ReuseSubtree(entity_id)` 跳过展开
   └─ 物理弹簧动画 / 光晕仅更新 `Transform` 或 `Uniform` 槽位（标记免 Re-layout）
   │
   ▼  (0 序列化，Host 直接按切片指针读取 FrameArena 连续内存！)
3. Host (`lunaria-host-gfx`) 执行三阶段流水线（GPUI 模型）：
   ├─ [Layout] 持久化 TaffyTree 增量计算脏节点 + Text Shaping Cache 命中测量
   ├─ [Prepaint] 生成扁平空间 Hitbox 索引供下一帧输入命中
   └─ [Paint] Uber-Shader 图元合批 / Skia `RenderCommandBuffer` 提交 GPU (Metal/Vulkan)
```
