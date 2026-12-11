# Lunaria Surface Syntax v2 Concept — Modern Swift-Ergonomic & LLM-Default Design

> **状态：** Concept / RFC（草案）
> **范围：** `.luna` 表层语法（Lexer / Parser / AST 糖）与核心前端人体工学演进
> **非目标：** 不改变底层 32-bit 寄存器字节码 VM（`lunaria-vm`）、编译期非原子 ARC 算法、SlotMap `HandleKey`、`FrameArena` POD 隔离律以及 `bytemuck::Pod` 双宿主零拷贝 FFI 架构。

---

## 1. 背景与动机（Why Evolve Surface Syntax?）

Lunaria 的底层运行时架构（C99 字节码分发 + 编译期语义 ARC 消除 + 值/引用定义期物理分离 + 端侧毫秒级单趟热编译）已经验证了极高的工程可行性。但在编写数千行真实业务代码（如 `demo/` 下的 CommonMark 解析器与 UI 状态树）后，现有的 **“Lua `end` 块 + Odin/Zig 前缀类型混血语法”** 暴露了三个核心痛点：

1. **违背主流开发者与 LLM 的先验语料分布（Not LLM-Default）：**
   - Lunaria 的核心场景之一是 **端侧 AI Agent 0.5ms 动态生成现切界面与沙箱逻辑**。
   - 现代代码大模型 90%+ 的静态类型预训练权重集中在 TypeScript、Rust、Swift、Kotlin、Dart 与 Go（均使用 `{}` 代码块、`//` 注释与 `else if`）。
   - 现有语法一方面使用 `pub fn foo(x: i64) -> str` 强烈激活模型的 Rust/Swift 先验，另一方面却要求用 `--` 注释、`then ... do ... end` 闭合块、禁止同行 `else if`（E1068）、前缀 `?T`/`!T`，极易诱发 LLM 零样本生成时的低级语法幻觉。
2. **消除 UI 括号地狱无需退回 `do ... end`：**
   - 初版选择 `end` 是为了规避 Flutter/Dart 的 `children: [...]` 括号地狱。但 SwiftUI 与 Jetpack Compose 早已证明：**花括号 `{}` + 尾随块（Trailing Block）** 既能彻底消灭 `children: [...]` 嵌套噪音，又能保持主流 C/Swift 系家族肌肉记忆。
3. **前端人体工学缺口导致业务代码退化为“胖结构体样板”：**
   - 缺少字段默认值、构造器命名参数合成、带载荷代数枚举（Tagged `enum`）以及表达式级 `if` / `match`，导致编写 AST 或 UI 状态机时被迫将所有变体字段平铺在巨型 `ref struct` 中并手写大量冗余初始化代码。

---

## 2. 核心设计哲学：Swift 骨架 + Rust/Dart 3 爽点 + 0.5ms 编译红线

Lunaria v2 表层语法锚定在 **“极速字节码版精简 Swift”**，博采现代语言最大公约数，同时严格剔除任何拖慢编译速度的特性。

### 2.1 四大核心原则

1. **顺应最大公约数（LLM-Default First）：**
   - 代码块一律使用 `{ ... }`，单行注释使用 `//`（文档注释 `///`），分支自然支持 `else if`。
   - 无分号（换行自动断句），变量声明采用 `let`（不可变）与 `var`（可变），类型采用 `name: Type` 后置注解。
2. **零括号冲突的构造器铁律（`Type(field: val)`）：**
   - **废除 `Type { field = val }` 花括号结构体字面量**，统一采用 Swift / Kotlin / Dart / Python 风格的**圆括号命名参数构造**：`Vec2(x: 100.0, y: 200.0)`。
   - **编译器收益：** 彻底根除 Rust/Go/Odin 中经典的 `if x == Foo { ... }`（结构体字面量 vs 代码块）语法歧义！`{` 在调用后 100% 是尾随 UI 子树块，在控制流后 100% 是语句块，在表达式首位仅用于字典字面量 `[k: v]` 或块表达式，LL(1) 单趟解析器更短、更快、零回溯。
3. **避开跨语言符号歧义陷阱：**
   - **路径访问万物皆 `.`**：模块、静态成员、枚举变体统一用 `.`（`math.Vec2`、`LoadState.Idle`、前导点简写 `.Idle`），绝不引入 `::`。
   - **不滥用 `!` 与 `&`**：在 Swift/TS/Dart/Kotlin 中后缀 `T!` 均代表“强制非空解包”，`&` 在 Rust 中代表“生命周期借用”。v2 采用后缀 `T?` 表示可选类型，采用零开销值语义 `throws` + `try` / `catch` 表示错误传递，彻底消除符号误读。
4. **坚守 0.5ms 单趟编译红线（What We Explicitly Reject）：**
   - **严禁 Swift 式双向约束类型求解（Constraint-based Type Inference）与任意运算符重载**：函数/方法签名必须显式标注参数与返回类型；局部变量仅做单向局部推导与单步预期类型（Expected Type）字面量上下文匹配。
   - **严禁传统 OOP 类继承层级**：`class` 仅代表“分配在非原子 ARC 堆上的引用聚合类型”（原 `ref struct`），不支持单继承或虚继承链，保持扁平内存布局。

---

## 3. 语法要素对照总览（v1 vs v2 Concept）

| 语言维度 | v1 现状（Lua/Odin/Zig 混血） | v2 Concept（现代 Swift/Rust/Dart 融合） | 设计理由与底层映射 |
| :--- | :--- | :--- | :--- |
| **注释与代码块** | 源码习惯用 `-- comment`（Lexer 虽兼容 `//`）；`then` / `do` ... `end` | 统一标准 `// comment`（及 `///` 文档注释）；`{ ... }` | 100% 契合主流语言与 LLM 最高概率 Token |
| **条件链** | `if c then ... elif c2 then ... end`（禁 `else if`） | `if c { ... } else if c2 { ... } else { ... }` | 消除 E1068 反直觉报错；支持作为表达式求值 |
| **值类型 vs 引用类型** | `struct` vs `ref struct` / `@arena struct` | `struct` vs `class`（及 `@arena class` / `@arena struct`） | Swift / C# 直觉：一眼区分栈/Pod 内联值与 ARC 堆引用 |
| **对象构造与默认值** | `Foo{ a = 1, b = "" }`（无默认值） | 字段支持 `b: str = ""`；构造统一 `Foo(a: 1)` | 干掉 70% 样板构造函数，同时消除 `if x == Foo {` 解析歧义 |
| **方法声明** | `fn (p: Panel) view(dt: f32) -> Node` | 写在类型 `{}` 内：`pub fn view(self, dt: f32) -> Node` | 内聚性更强，契合 Swift / Rust / Python / TS 直觉 |
| **容器类型** | `[]T`（切片）、`[..]T`（动态数组）、`[K]V`（字典） | `[T]`（动态数组）、`Slice<T>`（只读视图）、`[K: V]`（字典） | `[T]` 与 `[K: V]` 原生契合 Swift 直觉；只读传参自动走 `isCursor` 借用 |
| **可选类型与解包** | 前缀 `?T`；`if opt \|v\| then` | 后缀 `T?`；`if let v = opt { ... }` & `guard let v = opt else { ... }` & `a?.b ?? c` | 后缀 `T?` 是 TS/Swift/Kotlin/Dart 绝对共识；`guard let` 极大扁平化早退代码 |
| **错误处理** | 前缀 `!T`；`expr catch \|e\| do ... end` | 函数标注 `throws -> T`；调用 `try expr` / `try? expr` / `try expr catch err { ... }` | 表层如 Swift 般自然，底层仍编译为零栈展开的值返回寄存器约定 |
| **代数枚举与模式匹配** | 仅单元 `enum`；语句级 `match ... case .A => ... end` | 带载荷 `enum`；表达式/语句双栖 `match x { .A => ..., .B(v) => ... }` | 吸收 Rust / Dart 3 最爽的紧凑 `match`，避免 Swift 冗长的 `case .b(let v):` |
| **字符串插值** | `f"val = {x:.2}"` | 保留 `f"val = {x:.2}"` | 比 Swift `"\(x)"` 更贴近 Python/Rust/LLM 直觉，且复用现有零解析字节码指令 |
| **声明式 UI 子树** | `ui.Row(gap = 8.0) do ... end` | `ui.Row(gap: 8.0) { ... }` | SwiftUI / Compose 同款尾随块，零 `children: []` 噪音，编译为 `CTX_PUSH`/`CTX_POP` |

---

## 4. 完整代码全景展示（Side-by-Side Showcase）

### 4.1 场景一：高刷 Skia 声明式 UI、Shader 绑定与异步状态机

```swift
import std.math
import std.ui

// 1. 纯值 struct：栈分配 / 父结构体内联，自动对齐满足 bytemuck::Pod，零拷贝直通 Skia Uniform
pub struct HaloUniforms {
    pub var time: f32
    pub var center: math.Vec2
}

// 2. 带载荷代数枚举（Tagged Union）：编译期确定固定槽位大小，无需堆分配
pub enum LoadState {
    Idle,
    Loading(f32),
    Ready(RID),
}

// 3. ARC 引用 class：分配在非原子 ARC 堆，支持字段默认值与合成命名构造器
pub class SandboxPanel {
    pub var elapsed: f32 = 0.0
    pub var state: LoadState = .Idle
    pub var is_debug: bool = false
    pub var halo_shader: RID

    pub fn view(self, dt: f32, title: str?) throws -> ui.Node {
        let header = title ?? "Untitled"
        let quick_tags = ["cyber", "neon", "rain"]

        // 圆括号 + 冒号命名构造，嵌套清晰且与代码块 `{}` 零语法冲突
        let uniforms = HaloUniforms(
            time: self.elapsed + dt,
            center: math.Vec2(x: 100.0, y: 200.0),
        )

        // 零开销值错误捕获：既能向上 `try` 传播，也能就地 `catch` 兜底
        let badge = try self.load_badge() catch err {
            return ui.Text(f"Error: {err}")
        }

        // 链式修饰符 + 尾随 `{}` 子树块（底层直接发射 CTX_PUSH / CTX_POP）
        return ui.Portal(mode: .CloudPopup).shader(self.halo_shader, uniforms) {
            if let t = title {
                ui.Heading(t)
            } else if self.is_debug {
                ui.Heading(header)
            }

            match self.state {
                .Idle => ui.Text("Idle"),
                .Loading(p) => ui.Spinner(progress: p),
                .Ready(tex) => ui.Image(tex, fit: .Cover),
            }

            ui.Row(gap: 8.0) {
                for tag in quick_tags {
                    ui.Chip(tag)
                }
                badge
            }
        }
    }
}
```

### 4.2 场景二：AST 数据建模与递归转换（对比 `demo/ast.luna` & `renderer.luna`）

借助带载荷 `enum`、字段默认值与 `match` 表达式，原先需要上百行样板构造函数的 AST 与 HTML 渲染代码被大幅压缩且具备编译期穷尽检查：

```swift
import str_util

pub class LinkDef {
    pub var url: str
    pub var title: str = ""
}

// 用真正的代数枚举替代原先塞满空字段的胖结构体，非法状态在类型层面不可表示
pub enum Inline {
    Text(str),
    SoftBreak,
    HardBreak,
    CodeSpan(str),
    RawHtml(str),
    Emph([Inline]),
    Strong([Inline]),
    Link(url: str, title: str, children: [Inline]),
    Image(url: str, title: str, alt: str),
}

pub fn render_inlines(nodes: [Inline], defs: [str: LinkDef]) -> str {
    var out = ""
    for node in nodes {
        // match 直接作为表达式返回值，彻底告别到处漏赋值的临时可变变量
        let chunk = match node {
            .Text(t) => str_util.escape_html(t),
            .SoftBreak => "\n",
            .HardBreak => "<br />\n",
            .CodeSpan(code) => f"<code>{str_util.escape_html(code)}</code>",
            .RawHtml(html) => html,
            .Emph(children) => f"<em>{render_inlines(children, defs)}</em>",
            .Strong(children) => f"<strong>{render_inlines(children, defs)}</strong>",
            .Link(url, title, children) => {
                let href = str_util.escape_html(url)
                let inner = render_inlines(children, defs)
                if title != "" {
                    f"<a href=\"{href}\" title=\"{str_util.escape_html(title)}\">{inner}</a>"
                } else {
                    f"<a href=\"{href}\">{inner}</a>"
                }
            },
            .Image(url, title, alt) => {
                let src = str_util.escape_html(url)
                let a = str_util.escape_html(alt)
                if title != "" {
                    f"<img src=\"{src}\" alt=\"{a}\" title=\"{str_util.escape_html(title)}\" />"
                } else {
                    f"<img src=\"{src}\" alt=\"{a}\" />"
                }
            },
        }
        out += chunk
    }
    return out
}
```

---

## 5. 语法细节与单趟解析器（LL(1)）无歧义保证

为了确保 `lunaria-syntax` 依然保持 **零分配 Lexer + 单趟无回溯解析 + 扁平 `AstArena`**，v2 语法在细节上做了如下精确约束：

1. **自动断句规则（Newline Semicolon Insertion，同 Go / Swift 简化版）：**
   - 当一行的末尾 Token 是标识符、字面量、`return`、`break`、`continue`、`?`（后缀类型，如 `x: str?`）、`)`、`]`、`}` 时，词法/语法层视换行符为语句终结。
   - 二元运算符（`+`、`-`、`&&`、`||`、`??`）或 `.` 链式调用若跨行书写，既可放在上一行末尾，也可在新行以 `.method(...)` 开头（Parser 在语句末尾若窥探到下一行非空首 Token 为 `.` 且紧接标识符，自动续接后缀链式调用）。
2. **`[` 开头的字面量单趟消解：**
   - `[]`：空数组字面量（由预期类型推导元素类型）
   - `[:]`：空字典字面量（Swift 标准写法，彻底区分空数组与空字典！）
   - `[e1, ...]`：解析首个表达式 `e1` 后，若紧跟 `:` 则进入字典字面量 `[k1: v1, ...]` 分支；若紧跟 `,` 或 `]` 则进入数组字面量分支——仅需在首个元素后窥探 1 个 Token，**零回溯**。
3. **尾随块 `{ ... }` 与控制流条件解耦：**
   - 因为结构体/类实例构造**强制使用圆括号 `Type(...)`**，`if cond { ... }`、`while cond { ... }`、`for x in xs { ... }`、`match expr { ... }` 的条件表达式中**永远不可能出现合法的尾随 `{}` 歧义**（若确实需要在 `if` 条件里调用带尾随块的函数，用括号 `(foo() { ... })` 包裹即可，与 Swift/Rust 规则完全一致）。
4. **`guard let` 早退绑定：**
   - 语法：`guard let x = opt_expr else { ... }` 或 `guard cond else { ... }`。
   - 类型检查器静态强制 `else` 块必须发散（`return`、`break`、`continue` 或 `throw`），并将解包后的非空绑定 `x` 注入当前外层词法作用域。

---

## 6. 对现有工程各 Crate 的改动影响评估

得益于当前清晰的 7-crate 分层架构，v2 表层语法演进的影响半径被严格收敛在编译器前端：

| Crate | 影响程度 | 说明 |
| :--- | :--- | :--- |
| `lunaria-handles` | **0%（无改动）** | `HandleKey` 奇偶版本与 `FrameArena` 与表层语法无关 |
| `lunaria-vm` | **0%~5%（基本不动）** | 32-bit 寄存器 ISA、C99 `musttail` 内核、ARC 堆、`.lbc` 格式完全复用（仅在落地带载荷 `enum` 或 `throws` 时按需复用多槽位寄存器移动与标签比较指令） |
| `lunaria-ffi` | **0%（无改动）** | `bytemuck::Pod` 布局校验、Shader 打包与 `LunariaUiStyle` 完全保持 |
| `lunaria-stdlib` | **极小（仅文档与测试源码）** | Rust 侧 `HostRegistry` 绑定签名完全不变 |
| `lunaria-syntax` | **核心重构区** | 更新 `lexer.rs`（`//` 注释、移除 `end`/`then`/`elif` 等冗余关键字，新增 `class`/`guard`/`throws`）与 `parser.rs`（`{}` 块、后缀 `T?`、`Type(k: v)`、尾随块、`[:]` 字典） |
| `lunaria-compiler` | **渐进增强区** | 阶段 1 仅适配新 AST 即可跑通全部现有语义；阶段 2 渐进补齐字段默认值合成、表达式级 `if`/`match`、带载荷 `enum` Lowering 与 `throws`/`try` 值错误语法糖 |
| `demo/` & `tests/` | **源码迁移** | 可编写一次性 AST 格式化转换脚本或分批将 `.luna` 示例迁移至 v2 语法 |

---

## 7. 推荐实施路径（Phased Migration Plan）

1. **Phase 1 — 纯表层换肤（Surface Reskin，零语义风险）：**
   - 在 `lunaria-syntax` 中切换至 `//`、`{}`、`else if`、`struct`/`class`、`T?`、`[T]`/`[K: V]`、`Type(field: val)`、`if let` 与方法内联声明；保持 `CORE_SEMANTICS` 的底层求值顺序与算术规则 100% 不变，跑通全套现有 VM 与编译器测试。
2. **Phase 2 — 生产力核心解锁（Ergonomics Unlock）：**
   - 在 `lunaria-compiler` 中打通 **字段默认值自动填充**、**表达式位置的 `if` 与 `match`** 以及 **`guard let` 早退解包**。
3. **Phase 3 — 代数数据类型与零开销 `throws`（Full v2）：**
   - 落地 **带载荷 `enum`（Tagged Union）+ 穷尽模式匹配** 与 **`throws` / `try` / `try?` / `catch`** Lowering，并用 v2 重写 `demo/` 验证代码体积与可读性收益。

---

## 8. 待定微调开关（Open Decisions）

在正式启动 `lunaria-syntax` 改造前，以下 3 个风格小开关可按偏好最终拍板：

1. **函数关键字：** 保留短促的 **`fn`**（Rust/Kotlin 偏置，推荐，打字更少且与 `pub fn` 顺滑衔接）还是改为 **`func`**（纯血 Swift/Go 偏置）？
2. **方法接收者：** 显式写 **`fn view(self, dt: f32)`**（Rust/Python 风格，静态方法与实例方法一眼区分，无需额外 `static` 关键字）还是隐式 `self` + `static fn`（Swift/Dart 风格）？
3. **标准库与字段命名惯例：** 保持现有的 **`snake_case`**（`load_badge`、`is_debug`）还是切到 Swift/Dart 的 **`camelCase`**（`loadBadge`、`isDebug`）？
