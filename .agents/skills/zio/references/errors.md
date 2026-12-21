# Zio 诊断与报错速查（spec/11-errors.org × langs/core/src/error.rs）

## 文本形态

- 会话面：`Error: <message> at line L, col C`（行列从 1 计；无位置省略后缀）。CLI 顶层以 `Error: ` 前缀打到 **stderr**。
- 编译器诊断：`<category>: <message>`（可带 `(related: line, col)`），category 是稳定 slug（见下表）。
- 结构化：`zio check --json` / `zio test --json` 输出 `{"code":"ZIO-E…","category":"…","severity":"error","message":"…","file":"…","span":{…},"hint":"…"}`。`:warn` 诊断与 `ZIO-E*` 永不写 stdout 裸文本；span 至多出现一次。
- 错误归属：宏展开内错误归**调用点** span；`UninitializedBinding` 主 span 指向读取处、载荷带定义位置。
- 条件实例：`:message` 纯文本（不含行号尾缀）、位置在 `:span`、载荷在 `:data`。

## 码表（spec R-ERR-10）

| 码段 | 码 | 覆盖 |
|---|---|---|
| 解析与绑定 | E001 | `SymbolNotFound` / `UndefinedFunction` / `GenericFunctionNotFound` |
| | E002 | `FunctionHint` / `HeadValueHint` / `SpecialFormHint`（命名空间错置与特殊形式误用） |
| | E003 | `UninitializedBinding` |
| | E004 | `InvalidForm` / 解析错误 |
| | E005 | `MacroError` |
| 类型与调用 | E006 | `TypeError` / `TypeCheck` / `NotAFunction` / `NotAGenericFunction` |
| | E007 | `WrongArgCount` / `WrongArgCountMin` / `MissingRequiredArg` / `WrongArgCountRange` |
| | E008 | `IndexOutOfBounds` / `DivisionByZero` |
| | E009 | `RecurNotTail` / `RecurWithoutLoop` |
| 效应与预算 | E010 | `UnhandledEffect` / `EffectCannotResume` / `ContinuationBarrier` / `EffectContinuationWrongRun` / `EffectContinuationWrongFiber` / `CleanupSuspensionRefused` / `ReleasedResourceReentered` / `InvalidExtentOptionCombination` |
| | E011 | `CapabilityDenied` / `ReadOnlyPath` / `QuotaExceeded` |
| 宿主与条件 | E012 | `LoadError` / `EncodingError` |
| | E013 | `Cancelled` / `FiberCancelled` / `TimedOut` / `FutureDeadlock` |
| | E014 | `Condition`（含 `TestFailure` 与 `no-matching-arity` 等未捕获条件） |
| | E015 | `Cffi` |
| 编译期专项 | E101..E105 | `handle` 子句 / 重复效应 / 选项 / 参数错误 |
| | E106..E108 | `declare` 畸形 / 冲突 / 闭合 `:effects` 内开放调用 |
| | E109 | 导出未声明符号 |
| 兜底 | E999 | 尚未细分；新增稳定错误类须分配独立码 |

> 注意：spec 表把 `TimedOut` / `Cancelled` 写在 E011，`error.rs::diagnostic_code()`（:1905-1912）实际把 `CapabilityDenied` / `ReadOnlyPath` / `QuotaExceeded` 归 E011，`Cancelled` / `FiberCancelled` / `TimedOut` / `FutureDeadlock` 归 E013。以 `--json` 返回的 `code` 为准。

## 报错 → 根因 → 修复

### E001 解析与绑定

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `symbol not found: x` | 值位（或头位四槽）全部未命中 | 定义/导入该名；模块头 `(require [path :refer [x]])`；检查拼写与保留根（`io`/`fs`/`net`/`test` 由 Edition 决定） |
| `undefined function: f` | 头位 Lisp-2 四槽未命中 | 用 `defun` 定义或 `#'` 引用；若 `f` 是值槽里的函数 → `(call f …)` |
| `generic function not found: g` | `defmethod` 目标名在函数槽无泛型 | 先 `(defgeneric g (…))` |
| `find-class` 报 symbol not found | 反射没有 `find-class` 入口 | 用 `(class-of instance)` 或 `defclass` 绑定的类名值 |

### E002 命名空间错置（Lisp-2 提示）

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `unbound variable: inc (inc names a function; use #'inc to reference it)` | 把函数名当值用 | 写 `#'inc`（hint：`use #'inc to reference function 'inc' as a value (Lisp-2)`） |
| `head 'f' names no function: a value binding of 'f' exists — call it explicitly with (call f ...)` | 头位写了值槽名 | `(call f …)`；或把 `f` 定义成函数槽（`defun`/`flet`/`labels`） |
| `X is a special form, not a function value; query it with (help 'X) or (doc 'X)` | 对特殊形式取函数值 | 不要 `#'if`；用 `(help 'X)` / `(doc 'X)` 查询 |

### E003 未初始化前向绑定

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `uninitialized binding: x (defined at line L, col C)` | 读取已声明未初始化的值位（前向引用、`let` 并行求值引用同批绑定） | 改 `let*`；调整定义顺序；函数互递归用 `labels` |

### E004 / E005 形态与宏

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `invalid form: …` | 特殊形式/宏参数形状错误 | 对照 `patterns.md` 的冻结写法；注意 `(fn () …)` 与 `(fn (() …))` 形制不同 |
| `macro error: …` | 宏展开失败 | 错误归因在**调用点**；按展开链定位宏体；`defmacro` 内用 `gensym` |
| Reader 类型化拒绝：`UnexpectedEOF` `UnexpectedToken` `UnknownDispatch` `OddMapElements` `MalformedString` `IntegerOutOfRange` `MalformedNumber` `UnterminatedBlockComment` `NothingBeforeDot` `ExtraFormAfterDot` `DottedTailOutsideParenList` `RationalLiteralDivisionByZero` `NestingTooDeep`(>4096) | 词法/读错误 | 未知 `#` 组合一律拒绝；空名关键字 `:` 与裸 `::` 拒绝；`1e400` 拒绝，非有限浮点只能 `#f(inf)` |

### E006 类型与调用

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `not a function: integer 5` | `call` / 头位应用到非函数值 | 确认值是函数（`#'f`）、续体或可调用对象；宏值不可调用 |
| `type error: expected list or vector, got …` | `apply` 最后一个实参不是集合 | 最后一个实参给 list/vector/nil；只展开最后一个 |
| `type error: expected …, got …` | 内建/`the`/`check-type` 类型不符 | 修实参类型；`set-slot!` 写 `:readonly` 槽也以 `type-error` 报 |
| `g is not a generic function (found …); use (defgeneric g …) to define one` | `defmethod` 目标不是泛型函数 | 先 `defgeneric`；内建/宿主泛型函数扩展点默认关闭 |
| `slot not found` | 槽不存在于类 | 检查槽名 keyword；用 `class-slots` 查 |

### E007 / E008 / E009 参数、越界、recur

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `wrong argument count: expected N, got M` / `expected at least N` / `expected between A and B` / `missing-required-arg: …` | 内建或单参数表 arity 不符 | 补/删实参；多 arity 用多分支形制 |
| `uncaught-condition: no-matching-arity at line L, col C [1 2] 3` | 多分支无匹配（条件形态，E014） | 加分支或 `&rest` 分支；固定数优先、不回退 |
| `invalid-keyword-arg` | `&key` 未声明键 / 奇数尾 / 多余位置实参 | 声明键或加 `&rest` |
| `index out of bounds: index I but length is L` | `get`/`nth` 越界 | 先查 `count`；向量 `get` 越界类型化拒绝 |
| `division by zero` | 二元除零或精确数除零 | 守卫；仅单参 `(/ 0.0)` 走 IEEE 倒数 |
| `recur not in tail position` / `recur without loop frame` | `recur` 不在 `loop` 尾位 | 移到 `loop` 尾位；hint 见 `diagnostic_hint()` |

### E010 效应与续体

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `unhandled effect: op` | 无处理器匹配该操作 | 加内层 `handle` 子句或 `(&else …)`；`try` 的 `unhandled-effect` 类别可捕获 |
| `effect-cannot-resume: this handle is abortive — the request was delivered with the non-resumable mode` | 非致命错误以不可恢复模式交付，子句却调 `resume` | 错误恢复走 `restart-case`，不在 `zio/error` 子句里 `resume` |
| `effect-continuation-wrong-run: …` / `effect-continuation-wrong-fiber: continuation captured in A cannot be invoked from B` | 跨 run / 跨 Fiber 调用续体 | 续体只在本会话、同堆、同线程内使用；`#'resume` 别传出生命周期 |
| `effect-continuation-already-resumed` | `&once` 二次恢复 | 需要多次恢复用普通子句，不用 `&once` |
| `continuation barrier: <boundary>`（boundary ∈ `:host-callback` `:js-callback` `:py-sidecar` `:wasm-export` `:c-callback`） | 在 barrier 域内捕获的续体于域退出后被调用 | 不要把回调里捕获的续体交给宿主保存；异步回调只投递纯载荷到原 VM 线程 |
| `cleanup-suspension-refused: a cleanup cannot suspend during a cancellation unwind ('op')` | 取消清理期间 `perform` | 清理钩子内不做效应 |
| `continuation-reentered-released-resource: …` | 重入已释放的独占 Extent（`:reentry :deny`） | 不保存并重放 `with-open` 内的续体 |
| `invalid-extent-option-combination: …` | `(:cleanup :each-exit :reentry :deny)` | 用 `boundaries.md`/`patterns.md` 三合法格之一 |

### E011 / E012 / E013 宿主、预算、调度

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `capability denied: X` / `capability-denied: environment X` / `file access denied: P is outside every granted root` | 会话未授予该能力；名字**已绑定**，缺的是授权 | 脚本级 `--grant argv,exit,js`、`--grant-net …`；`require` 不授予权限；库/宏不得自行扩权 |
| `run cancelled after N evaluation steps` | `--step-limit` 耗尽 | 加预算或优化；fuel 与超时分别记账 |
| `fiber cancelled: …` | TaskScope 取消收割 | 不要在取消路径吞错 |
| `deadlock: future F dereferenced from its own fiber` | 同 Fiber 内 deref 自己的 Future | 交给另一 Fiber 计算；catch 类别是 `error`，`:type` 是 `deadlock` |
| `load-error` / `encoding-error` | 模块装载或解码失败 | 检查模块头字面形态、路径与编码 |

### E014 / E015 条件与 CFFI

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `uncaught-condition: <name> <payload…>` | 条件未被任何 catch/handler 接住 | 加对应类别或类子句；`restart` 转移不被 catch 拦截 |
| `cffi-<kind>: <message>` | C 面 Tier1 边界错误（未声明类型、释放后使用、句柄入镜像…） | 只用显式声明的整浮标量/NUL 字符串/字节缓冲/不透明指针；绑定显式释放函数 |

### E101..E109 编译期专项（`CompilerDiagnosticKind::as_str()`）

| 码 | category slug | 典型根因 | 修复（含 `diagnostic_hint`） |
|---|---|---|---|
| E101 | `invalid-handle-clause` | `handle`/`handler` 子句畸形 | 子句形制：`(&shallow)` / `(&state ((acc 0)))` / `(&result (v) …)` / `(&once op params form+)` / `(op params form+)` / `(&else params form+)` |
| E102 | `duplicate-effect-clause` | 同一 handler 重复声明同一操作/元子句 | 元子句各至多一次；操作子句按书写序取首个命中 |
| E103 | `invalid-handle-option` | 选项值非法（如参数表传 `nil`、Extent 组合非法） | 参数表用 `()`/`[]`；Extent 三合法格 |
| E104 | `unsupported-handle-option` | 未知选项名 | 对照 ADR-007 文法 |
| E105 | `invalid-effect-parameters` | 效应参数表形状错误 | 传 `nil` 当参数表会被拒；用 `()` |
| E106 | `invalid-declare-clause` | `declare` 位置或形状错误 | hint：放在模块顶层或 `defun`/`fn`/`let`/`let*`/`loop`/`flet`/`labels` 块首 |
| E107 | `declare-conflict` | 同名声明冲突 | 合并 `type`/`ftype`/`returns`/`effects` 声明 |
| E108 | `open-effect-call` | 显式闭合 `:effects` 内调用开放效应 | hint：声明被调方闭合 `:effects`，或用匹配的 `(handle …)` 包住调用 |
| E109 | `undeclared-export` | `(typecheck :strict)` 下导出未声明符号 | hint：导出前加 `(declare #'fn (Fn …))` |

### ZOS 类系统（zos/class.rs、zos_forms.rs）

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `class X cannot inherit from sealed class Y` | 继承 `(:sealed true)` 类 | 去掉该超类，或让 Y 不 sealed |
| `sealed class X cannot use custom metaclass M` | sealed 禁自定义元类 | 去掉 `(:metaclass M)` |
| `class X is sealed and cannot be redefined` | 对 sealed 类再 `defclass` | 新建类名 |
| `class X is already defined as open — cannot change :sealed on redefinition` | 重定义时改 `:sealed` | 保持原 `:sealed` 值 |
| `class X is sealed and cannot be updated with update-class` | 对 sealed 类事务迁移 | sealed 类布局固定，不可迁移 |
| `(:sealed bool) requires true or false` / `:sealed given twice in one defclass` | 类选项畸形 | 写一次 `(:sealed true)` |
| C3 线性化不一致 | 继承图冲突 | 调整超类顺序 |
| 不兼容重定义报错并指向 `update-class` | 同名 `defclass` 的 diff 需要迁移 | 用 `(update-class name supers slots migrations)`，每个增/删/类型变槽配迁移函数 |

### 参数表（patterns.rs）

| 真实文案 | 根因 | 修复 |
|---|---|---|
| `…rest marker is retired (ADR-096 S3): write &rest name`（patterns.rs:416） | 旧式 rest 标记 | 写 `&rest name` |
| `unknown lambda-list keyword {s} (supported: &optional &rest &key)` | 未知段标记 | 只用 `&optional` / `&rest` / `&key` |
| `&optional/&rest/&key items accept a name, not a destructuring pattern` | lambda-list 项写了 `[a b]` | 用名称或 `(name initform)`；解构放普通必需位 |

## catch 类别与类型是两件事

- `(catch division-by-zero e …)`：`e` 是错误 map，`:type` 是字符串（或 `:deadlock` 关键字），`:message` 带位置尾缀。
- `(catch DivisionByZero e …)`：`e` 是条件实例，`:message` 纯文本、`:span` 位置、`:data` 载荷。
- `RestartRequested` 不被 catch 拦截；`unhandled-effect` 可被 `any` 捕获；其余一律 `error`。
