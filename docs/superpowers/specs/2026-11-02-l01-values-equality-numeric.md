# L01 规格：值相等／哈希、数值合同与身份（EKO-004 输入）

日期：2026-11-02。状态：**Proposal / L01 工作包规格草案，未采纳**。本文只固定现状证据并提出待采纳决定；任何 breaking 项须按文内版本边界另行采纳，不得当作现行 API。

关联：[架构评审](../../language-ecosystem-review.md) §B2/B3/B5/B6 · [路线图](../../ecosystem-roadmap.md) L01 行 · [语言参考](../../language-reference.md) · [条件系统合同](2026-10-16-zio-condition-restart-contract.md)。

语料（本 checkout 实跑，2026-11-02，macOS arm64，rustc 1.99.1，dev profile，HEAD 5795dce fresh build）：

- `examples/corpus/values-equality.zio`
- `examples/corpus/numeric-edges.zio`
- `examples/corpus/zos-identity.zio`
- `examples/corpus/errors-cleanup.zio`

每个观察行都以 `(println "label: " …)` 输出标签；下文"语料输出"即当日实际 stdout。

## 1. 现状合同（已实现，语料核证）

### 1.1 相等与哈希按值类别区分

实现：`langs/core/src/value.rs` `impl PartialEq for Value` / `impl Hash for Value`（L259–323）。

| 观察 | 语料输出 | 源码依据 |
| --- | --- | --- |
| 整数跨 f64 安全边界精确比较 | `int exact: true / false` | `Integer(a) == Integer(b)`，i64 精确 |
| 整数与浮点不同类别，互不相等 | `1 vs 1.0: false` | 无跨变体分支，`_ => false` |
| 浮点按位相等：`0.0` 与 `-0.0` 不等 | `0.0 vs -0.0: false` | `f64::to_bits()` 比较 |
| 非有限浮点：`inf` 自等 | `inf equal self: true` | 同位型比较；NaN 按位型也应自等（见 §2.3） |
| `nil` 与 `'()` 不等 | `nil vs '(): false` | 不同变体 |
| 字符串/关键字/符号/字符按类别值相等；跨类别不等 | `string vs keyword: false` | 各自分支 |
| list/vector 各自元素相等；list 与 vector 不等 | `list vs vector: false` | 各自分支 |
| 函数按 Arc 指针身份：同义不同体不等 | `distinct fn same body: false` | `Arc::ptr_eq` |
| Buffer/Future/Channel 按 Arc 身份 | `distinct buffer: false` | `Arc::ptr_eq` |
| NativeFn 按注册 id 相等 | —（未直接观察） | `NativeFn::eq`（value.rs:106） |

**哈希与相等一致**：Hash 先混入 discriminant，再按变体取位型/指针；Float 用 `to_bits()` 哈希。语料 `map 1 -> :int ; map 1.0 -> :float` 证明整数与浮点键落在不同槽；`mz -0.0 default: :not-found` 证明 `0.0` 与 `-0.0` 是不同键；`minf inf -> :inf` 证明 `inf` 可作键并回查。

**`get` 缺键语义**：二参 `(get m missing)` 报 `key not found in map` 错误；三参形式返回默认值。这也是现状合同的一部分（不冒充"返回 nil"）。

### 1.2 数值合同

实现：`langs/core/src/builtins/numeric.rs`（`wrapping_add/sub/mul/div`，L61–99）。

| 观察 | 语料输出 |
| --- | --- |
| 加减乘溢出按 64 位回绕 | `max+1 wraps: -9223372036854775808`；`min-1 wraps: 9223372036854775807`；`mul wraps: 0` |
| 整数除法向零截断 | `(/ 7 2): 3 ; (/ -7 2): -3` |
| 整数与浮点除零均为具名 `division-by-zero` 错误 | `div0: :division-by-zero`；`float div0 refuses: :division-by-zero` |
| `mod` 仅整数，余数随被除数符号；`mod x 0` 为普通 error 类别 | `mod: 1 -1 :error` |
| 混入浮点即浮点算术 | `mixed: 3.5 3.5` |
| 混合比较不先把整数转 f64 | `mixed cmp: true`（`(< 9007199254740993 9007199254740994.0)`） |
| 非有限值拒绝排序；`sqrt` 拒绝非有限/负数 | `ord inf: :refused`；`sqrt -1: :refused` |
| 浮点显示可看似整数但类别不同 | `float display: 1 ; category check: false`（`1.0` 打印为 `1`） |
| `+`/`*` 至少一参；`=` 允许 0/1 参并返回 true | `+ arity: :wrong-arg-count`；`= arity: true true` |

**非有限浮点的来源边界（语料新发现）**：`inf` 只能经字面量（`1e999`）或乘法溢出（`(* 1.0e308 10.0)`）产生；除法拒绝零除数，`sqrt` 拒绝非有限输入，因此 **NaN 当前无法通过算术或字面量产生**。按位相等规则对 NaN 成立但没有可达来源；排序对 `inf` 拒绝。该边界直接影响 §2.3 的决定。

### 1.3 错误与清理基线（现状合同）

`try/catch`、`unwind-protect`、`signal-condition!`/`with-handlers`/`restart-case`/`invoke-restart` 的完整已采纳合同见[条件系统规格](2026-10-16-zio-condition-restart-contract.md)；本语料复核其可观察行为：

- 多个匹配 catch 由**源码最后一个**优先：`last catch wins: :last-handler`。
- 无 finally 子句（`(finally …)` 是普通表达式）；清理用 `unwind-protect` 表达。
- 清理在 handler 选择之前、退栈途中运行：`cleanup on error` 先输出 `cleanup-1/2 ran` 再进入 catch。
- 清理失败不覆盖原错误：`"original" at …; during cleanup: "cleanup-failed" at …`。
- `error!` 条件可被 `catch any` 捕获，`*error*` 携带名字与载荷：`uncaught-condition: boom … 7`。
- 错误类别具名且携带来源：`symbol not found` / `not a function` / `wrong argument count` 均带行列。

### 1.4 ZOS 身份与反射（语料新发现）

实现：`langs/core/src/builtins/zos_access.rs`、`langs/core/src/value.rs`（`Object(a) == b` 委托 `ZosObject: PartialEq`）。

| 观察 | 语料输出 | 含义 |
| --- | --- | --- |
| 不同实例、相同槽值 **相等** | `distinct instances same slots: true` | ZOS 实例相等目前是**结构性**（类+槽逐值），不是身份 |
| 无槽更新原语 | `no slot writer: :no-such-primitive`（`setf-value`/`set-slot`/`setf` 均不存在） | 实例槽只能在 `make-instance` 时赋值 |
| `defclass` 不把类名绑定为值 | `make-instance` 按名解析注册表；类名符号不能传给反射原语 | 类不是一等值 |
| 反射原语接受实例 | `cpl: (Sub Counter)`（经实例取 `header().class`） | `class-of` 返回类**名符号** |
| accessor 元数据不安装函数 | `accessor metadata only: :no-accessor-function` | 读槽只有 `slot-value` |
| 增加方法后分派更新且基类不受影响 | `after add-method: :sub-primary`；`base class unaffected: (:primary 7)` | GF 缓存失效按现有合同工作 |

### 1.5 跨执行面发现：浮点常量阻断编译面（新 bug，未修）

语料七文件经 `zio compile → build --target native` 后，AST 面与 VM 面输出**五个文件逐字节一致**（binding-names、errors-cleanup、zos-identity、macro-phases、modules-alias），**两个文件在 VM 面无法启动**：

```text
Error: cannot execute values-equality.zioc: constant missing :value
```

最小复现：`(println 1.5)` 编译为 `.zioc` 后经 native bundle 启动即失败。根因（源码定位，未修改）：

- 序列化写键 `:bits`：`langs/core/src/bytecode.rs:3475-3478`（`Constant::FloatBits(b) => … map.insert(kind_kw("bits"), …)`）
- 反序列化读键 `:value`：`langs/core/src/bytecode.rs:3208`（`"float" => Constant::FloatBits(int_val("value")? …)`)

serde wire 路径（`WireConstant::Float { bits }`，L3948/3972）自洽，所以镜像/进程内 toolchain 合同未暴露此差异。**当前结论：含浮点字面量的程序在"编译→便携模块→独立应用"路径上不可运行。** 修复属语义实现包（须同时更新 map-wire 合同测试与双向键名），本文只登记事实与复现命令：

```sh
printf '(println 1.5)\n' > /tmp/snip.zio
./target/debug/zio-cli compile /tmp/snip.zio -o /tmp/snip.zioc
./target/debug/zio-cli build /tmp/snip.zioc --target native -o /tmp/snip-app
/tmp/snip-app   # → Error: … constant missing :value
```

## 2. 本次建议（待采纳，均非现行 API）

以下决定按"已采纳/建议"分列；标注 **[breaking]** 的项只能在新的语言版本边界生效，并须附迁移语料与 lint/文档说明（对照路线图 EKO-004 的退出条件）。

### 2.1 相等与哈希（建议冻结现状为核心合同）

- **建议**：把 §1.1 矩阵原样冻结为 v1 合同——按值类别区分、浮点按位、身份类别按指针、Eq/Hash 一致性作为性质测试固定。理由：矩阵自洽、已有多执行面合同覆盖、改动收益不明确。
- **不建议**为 `(= 1 1.0)` 引入跨类别真值；需要数值等价时新增显式 `numeric=`，不改 `=`。
- **[breaking 候选，延后]** `=` 的 0/1 参恒真：与 `+`/`*` 的至少一参不对称。建议 v1 保持现状并在 reference 标注；若未来收紧，属新版本边界。

### 2.2 数值（建议：现状为 v1；溢出政策显式化）

- **建议**：v1 维持 i64/f64、回绕溢出、截断除法、除零报错、非有限拒绝排序。回绕当前是实现偶然（`wrapping_*`），建议升级为**声明合同**：reference 明确"四则整数运算溢出回绕"，并把四条回绕观察纳入 runtime 合同，防止静默改变。
- **建议**：NaN 不可达这一事实写进 reference（"当前算术不产生 NaN"）；若未来引入产生 NaN 的路径（FFI、解析），须同时定义其相等/哈希/排序与打印。
- **[breaking 候选，独立决定]** 溢出改为 checked/saturating/任意精度都是语义变更：各自需要独立规格、语料与版本边界，本文均不预设立场。
- 迁移语料：`numeric-edges.zio` 即 v1 行为语料；任何溢出政策变更须先复制该文件为"旧行为语料"。

### 2.3 ZOS 身份（建议：结构性相等显式化 + 身份原语立项）

- **建议**：reference 明确"实例相等 = 类与槽结构相等"（§1.4 已核证），不再让读者按 CLOS `eq` 直觉假设身份。
- **建议**：新增身份原语（如 `identical?`，基于指针）作为**新增能力**立项，不改变 `=`；映射键的行为随之可预测（同槽值实例会碰撞同一键——语料 `distinct instances same slots: true` 的直接推论，须写进合同）。
- **[breaking 候选，独立决定]** 若未来把实例相等改为身份制，属 v2 语义边界，需迁移语料；本文不采纳。
- **缺口登记**：槽更新原语缺失（§1.4）。是否引入 `set-slot`（共享身份变异）与类重定义语义，应与 I03/A01 的资源合同一起决定，本文仅记录缺口。

### 2.4 错误与清理（建议：以现有合同为基线，不新增语义）

- catch 末位优先、unwind-protect 错误保留顺序已由条件系统合同采纳；本语料仅复核。
- **建议**：把"清理在退栈途中、handler 之前运行"与"during cleanup 附注格式"补进语言参考的合同小节（文档同步，非语义变更）。

## 3. 验收与遗留

- 语料命令（本 checkout 实跑通过，exit 0）：
  `cargo run -p zio-cli -- examples/corpus/values-equality.zio`（其余三文件同型）。
- 多执行面：四文件 AST/native VM 输出一致；两个含浮点常量文件按 §1.5 登记为不可运行（bug 未修前，语料以 AST 面输出为准，VM 面结论待修复后补充）。
- 遗留：`sidecar_probe.rs:24` 硬编码旧仓库路径属独立测试缺陷（P00 记录）；浮点常量 map-wire 修复属语义实现包；`identical?`/`set-slot` 立项决定待采纳。
