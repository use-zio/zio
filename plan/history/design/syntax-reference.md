# Zio 语法速查

本页是“现在怎样写程序”的入口，不是新语言提案。详细语义以[当前语言参考](../../../book/language-reference.md)及下列源码为依据；能力发行状态仍查[特性矩阵](../../feature-matrix.md)。

**验证：2026-11-04，当前源码 debug CLI 的八个独立 stdin 会话全部运行成功，stdout 与本页逐字一致，stderr 为空。** 每个 `zio` 代码块均为独立程序，不依赖上一块、外部文件、额外授权或原生扩展；可逐块送入仓库根目录的 `cargo run -q -p zio-cli -- -`，已有 CLI 则使用 `zio -`。每块末尾是 `println`，返回 `nil`，避免 CLI 额外打印最终值。紧随其后的 `text` 块是此次核对的预期 stdout；该验证不是跨平台或性能验收。

## 1. 阅读规则与当前入口

| 标记 | 含义 |
| --- | --- |
| 当前 | 当前源码具有该形式；不自动等于各发行目标都验收通过 |
| 目标 | 用户已确认的能力方向，尚不能据此写出可运行 API |
| 待定 | 需要设计选择；本页不替用户采纳语法 |

默认脚本、REPL 和 `require` 的源码入口现在是**逐顶层形式编译并在 VM 执行**，不是旧的“默认 AST、可选 VM”。一个顶层宏定义执行后，下一个形式编译时可见它；整文件 AOT 编译仍有独立的展开阶段约束。参见 [`run_source`](../../../langs/core/src/vm/loader.rs) 与[语言参考的宏阶段说明](../../../book/language-reference.md#宏macroexpand-与-eval)。旧三执行面对照是历史验证记录，不是当前多语义权威架构。

下列仅是阅读记号，不是 reader 接受的源程序；`body...` 代表零个或多个表达式，方括号在实际程序中通常是真正的向量语法。

```text
program := expression*
call    := (head argument*)
binding := [name initializer ...]
fn      := (fn [parameter ... & rest-name] body...)
```

## 2. 词法、值与括号

详见[表达式与值](../../../book/language-reference.md#表达式与值)、[数值合同](../../../book/language-reference.md#数值合同)和[引用与模板](../../../book/language-reference.md#引用与模板)。

| 写法 | 当前含义／边界 |
| --- | --- |
| `; 注释`、`;; 注释` | 到行尾；本页不承诺块注释 |
| `nil`、`true`、`false` | 空值、布尔；**只有 nil 与 false 为假** |
| `42`、`-3`、`1.5`、`1e3` | i64 整数或 f64 浮点，不是任意精度数值塔 |
| `"text"`、`#\a`、`#\space`、`#\newline`、`#\tab` | 字符串与单个 Unicode 字符 |
| `:ready`、`name`、`'name` | 自求值关键字、变量查找、符号数据 |
| `(f x)`、`()`、`'()` | 调用、求值为 nil 的空形式、作为值的空列表；后两者不等同 |
| `[x y]`、`#(x y)` | 向量，元素会求值；不是函数调用或参数解构 |
| `{:key value}` | 映射，键和值会求值；项数必须为偶数 |
| `#{1 2 2}` | 展开到 `set`，当前是 map-backed 集合，重复项合并 |

字符串转义为 `\n`、`\r`、`\t`、`\\`、`\"`；未知转义保留反斜线与后续字符，不等于完整 JSON 转义集。缺括号、未闭合字符串及 quote 后缺表达式是 reader 错误。

**当前数值边界：** 整数 `+`、`-`、`*`、取负及溢出的整数除法使用 checked 路径并报错，不静默回绕，也不自动提升为大整数。整数 `/` 当前**向零截断**；混入浮点转浮点，单参数 `/` 返回浮点倒数。`+`、`*` 至少一个参数。reader 先尝试 i64，再尝试 f64；超 i64 的整数字面量可能变成浮点并丢精度，不能拿它模拟大整数。核对源码：[`numeric.rs`](../../../langs/core/src/builtins/numeric.rs)、[`reader.rs`](../../../langs/core/src/reader/reader.rs)。

## 3. 求值、绑定与分支

详见[求值次序与控制流](../../../book/language-reference.md#求值次序与控制流)、[绑定、作用域与变异](../../../book/language-reference.md#绑定作用域与变异)。

| 形式 | 当前规则 |
| --- | --- |
| `(head arg...)` | 先 head，再从左到右实参；错误停止后续求值 |
| 向量／映射 | 向量左到右；映射每对先键后值，但各对间次序不保证 |
| `(do ...)` | 顺序执行，返回最后值；空 body 返回 nil |
| `(if test then else)` | 只执行命中分支，else 可省略 |
| `(and ...)`、`(or ...)` | 直接语法调用短路并返回操作数值；作为普通函数值传递则不短路 |
| `(cond (test body...) ... (else body...))` | **列表子句**，首个命中；不是平铺键值或向量子句 |
| `(def name expr)`、`(defn name [args...] body...)` | 当前作用域定义；局部 def 不强制写全局 |
| `(let [x init y init] body...)`、`let*` | **两者当前均顺序绑定**，后面的 initializer 看得到前面的绑定 |
| `(set! name expr)` | 更新最近已有绑定；名称不存在则在当前作用域建立绑定 |

闭包捕获定义处词法环境。绑定名为符号，不承诺参数或 let 解构。不要把 map 的打印顺序或副作用顺序当语言保证。

**示例 1：顺序绑定、变异、真假与截断。**

```zio
(def outer 10)
(println (let [x 2 y (+ x 3)] (* x y)))
(println (let* [x 2 y (+ x 3)] (* x y)))
(let [outer 20] (set! outer 21))
(println outer)
(println (if nil "yes" "no") (if false "yes" "no") (if 0 "yes" "no"))
(println (cond ((< 2 0) "negative") ((= 2 0) "zero") (else "positive")))
(println (/ 7 2) (/ -7 2))
```

预期 stdout：

```text
10
10
10
no no yes
positive
3 -3
```

## 4. quote 与 quasiquote

`'x` 等价于 `(quote x)`；反引号构造模板，`~` 求值，`~@` 拼接列表或向量。不是 Common Lisp 的逗号语法。嵌套模板按深度处理；映射允许键和值 unquote，不支持键值拼接；模板外 unquote、模板根处拼接和非序列拼接拒绝。详见[引用与模板](../../../book/language-reference.md#引用与模板)。

**示例 2：代码是数据，但不会自动执行。**

```zio
(println '(+ 1 2))
(println (let [x 3] `(+ ~x 1)))
(println `[0 ~@(list 1 2)])
(println (eval '(+ 1 2)))
```

预期 stdout：

```text
(+ 1 2)
(+ 3 1)
[0 1 2]
3
```

## 5. fn、rest、尾位置与 loop/recur

详见[函数、rest 与尾位置](../../../book/language-reference.md#函数rest-与尾位置)。`fn`/`defn` 的多个 body 顺序执行；固定参数精确匹配，`& rest` 收集剩余参数为**列表**，包括空列表。函数为一等值。

函数／do／let 的最后表达式、命中的 if／cond 分支末尾及 and／or 最后操作数可传递尾位置；实参、条件、initializer 不在尾位置。`loop` body 是单个表达式，多步用 `do`。**loop 的所有初值在外层环境求值**，不是 let 的顺序绑定。`recur` 只在 loop 尾位置，参数数目等于绑定数；先按旧一轮的绑定从左到右计算全部参数，再替换下一轮。不承诺函数级 recur，也不把完整 continuation 当作尾调用的同义词。

**示例 3：闭包、rest 与外层初值。**

```zio
(defn make-adder [k] (fn [x] (+ x k)))
(println ((make-adder 4) 3))
(defn collect [head & remaining] [head remaining])
(println (collect 1 2 3))
(println (let [x 9] (loop [x 1 y x] y)))
(println (loop [n 0 acc 0]
           (if (< n 5) (recur (+ n 1) (+ acc n)) acc)))
```

预期 stdout：

```text
7
[1 (2 3)]
9
10
```

## 6. 宏与 syntax-rules

详见[宏、macroexpand 与 eval](../../../book/language-reference.md#宏macroexpand-与-eval)。过程宏接收未求值代码，返回可转回表达式的数据；展开结果再求值。`macroexpand-1` 展开最外层一次，`macroexpand` 重复最外层展开，不遍历所有子表达式；它们与 `eval` 使用会话全局环境，不捕获调用点局部变量。编译期宏不能假装拥有尚未运行的局部捕获；不要在宏展开阶段放置依赖运行期顺序的 I/O。

`syntax-rules` 当前支持有序子句、`_`、literal、列表／定长向量模式，以及列表尾部 `...` 与对应模板替换。它会重命名部分引入绑定及其引用，但自由名仍在调用环境解析，literal 也不具备完整作用域等价：**不完整卫生**，不承诺任意嵌套 ellipsis、向量重复或完整 Scheme 语义。

**示例 4：两类宏，不引入展开期副作用。**

```zio
(defmacro twice [e] `(+ ~e ~e))
(println (twice 6))
(println (macroexpand-1 '(twice 3)))
(defmacro choose-first (syntax-rules () ((_ x y) x)))
(println (choose-first 7 (/ 1 0)))
```

预期 stdout：

```text
12
(+ 3 3)
7
```

## 7. module、require 与命名空间

详见[模块、命名空间与授权](../../../book/language-reference.md#模块命名空间与授权)。`module` 在新作用域运行，`:export`／`export` 只导出模块自身存在的绑定，不能导出继承名。已加载模块复用注册；文件查找是宿主 loader 的事，不是语法自动扩大权限。

| 写法 | 当前含义 |
| --- | --- |
| `(require :demo.math :refer [double])` | 导入指定的公开绑定 |
| `(require :demo.math :as math)` | **仍默认 refer 全部 exports**，并额外建立 alias map |
| `((get math :double) 3)` | alias 是关键字到值的映射，不是 `math/double` 命名空间 |
| `(demo.math/double 3)` | 从已加载模块解析公开名，不隐式加载文件 |

**示例 5：完全内存中的模块，无文件读取。**

```zio
(module :demo.syntax :export [double]
  (defn double [x] (* 2 x)))
(require :demo.syntax :as math)
(println (double 3))
(println ((get math :double) 4))
(println (demo.syntax/double 5))
```

预期 stdout：

```text
6
8
10
```

## 8. ZOS 多分派与方法组合

详见[ZOS 当前子集](../../../book/language-reference.md#zos-对象与多分派)。已有 `defclass`、`make-instance`、`slot-value`、`defgeneric`、`defmethod`；方法参数可写符号或 `(name Class)`，分派可约束多个参数。类支持当前 C3 继承线性化。primary、`:before`、`:after`、`:around` 与 `call-next-method` 已有实现；方法多步 body 使用单个 `do`。

组合概念为 around 包裹主链，before 在 primary 前，after 在 primary 后；具体继承优先级和 next-method 边界仍以对象合同为准。槽 `:accessor` 元数据**不自动安装访问函数**，任意 `:initarg` 到槽名映射也不能据此推断；示例使用同名槽关键字。`defpackage` 只记录 package/use/export 信息，不替代模块加载。

**示例 6：双参数约束和 around。**

```zio
(defclass Counter nil ((value :initarg :value)))
(defgeneric total [a b])
(defmethod total ((a Counter) (b Counter))
  (+ (slot-value a :value) (slot-value b :value)))
(defmethod total :around ((a Counter) (b Counter))
  (+ 1 (call-next-method)))
(println (total (make-instance Counter :value 3) (make-instance Counter :value 4)))
```

预期 stdout：

```text
8
```

## 9. 错误、condition、restart 与清理

详见[错误与 try/catch](../../../book/language-reference.md#错误trycatch-与-finally-边界)、[同步 condition/restart](../../../book/language-reference.md#同步-conditionhandlerrestart-与-cleanup)及[完整本地合同](../specs/2026-10-16-zio-condition-restart-contract.md)。

| 形式 | 当前边界 |
| --- | --- |
| `(try body... (catch type handler...))` | `*error*` 是字符串；多个匹配 catch 当前源码最后的匹配子句优先 |
| `(error! 'name payload...)`／`signal-condition!` | 名称求值后为符号，payload 左到右；未恢复产生结构化 condition 错误 |
| `(with-handlers ((name handler-fn) ...) body...)` | 最近动态 handler 优先；handler 普通返回表示拒绝处理，并非恢复 |
| `(restart-case body (name [args...] body...) ...)` | 绑定本地、同步、固定参数恢复入口 |
| `(invoke-restart 'name args...)` | 非普通错误；`catch any` 不截获 restart 转移 |
| `(find-restart 'name)` | 查找当前动态入口，找不到 nil；不能恢复已经退出的计算 |
| `(unwind-protect body cleanup...)` | 正常、错误、restart 转移和受保护 recur 都清理，保留 body 结果 |

清理由内向外；清理失败仍继续其余清理，原错误与清理错误按合同组合。**没有 finally 特殊子句**；不能拿 `(finally ...)` 充当资源保障。当前能力不是远程 restart、活动栈快照或取消恢复政策。

**示例 7：恢复前先清理。**

```zio
(println
  (restart-case
    (with-handlers ((read-failure (fn [c] (invoke-restart 'use-value 42))))
      (unwind-protect
        (error! 'read-failure "unavailable")
        (println "cleanup")))
    (use-value [value] value)))
(println (try (/ 1 0) (catch division-by-zero "caught")))
```

预期 stdout：

```text
cleanup
42
caught
```

## 10. 查询、IO 与 FFI 边界

详见[查询与帮助](../../../book/language-reference.md#查询与帮助)、[查询结果合同](ai-language-interaction.md#4-查询合同-v1zio-003)、[I/O 与浏览器](../../../book/language-reference.md#io-与宿主)和[原生 JavaScript 互操作](../../../book/language-reference.md#javascript-库互操作)。

| 当前入口 | 语法／语义提醒 |
| --- | --- |
| `(help 'name)` | 输出帮助，返回 nil；不执行该函数 |
| `(describe-symbol 'name)` | 返回结构化描述，缺名为 `:status :not-found`；keyword 查询模块 |
| `(apropos "text" 0 20)` | 分页名称／文档搜索，返回 items/offset/next-offset；不执行示例 |
| `(module-exports :demo.math)`、`(language-capabilities)` | 查询已加载模块／当前 runtime 能力，不偷偷 require |
| `print`／`println`／`prn` | 字符串原文／带换行／可读表示；输出走宿主 IoHost |
| `read-line`、`slurp`、`spit`、`load` | 宿主 IO；权限由启动器决定；本页示例不调用 |
| `future-call`、promise、channel | 当前同步能力，不是并发调度保证；队列操作可能阻塞 |
| 原生 `js/` 包装与浏览器 bridge | 不同宿主装配；不是任何 CLI 或编译目标都隐含可用 |

查询针对根环境，不执行目标、宏、getter/printer 或示例，不隐式加载模块。未知签名／授权字段的 nil 不表示“零参数／不需要权限”。Agent 修改源码和 MCP 传输属于工具／宿主边界，不能把查询函数等同于授权写入或执行接口。文件模块 roots 与 IO 授权分开；导入库不能自行扩大权限。

当前原生 JS 有 QuickJS 包装，浏览器还有自己的 JS 句柄桥；高层双向 JS/Rust/Zig FFI 目标仍需独立合同，不能把已有 Rust 宿主原语注册说成完整高层 Rust FFI。嵌入式、浏览器及各 CPU/OS 的可用能力由宿主装配和验证决定。

**示例 8：查询缺名，不加载或执行目标。**

```zio
(println (get (describe-symbol 'syntax-reference-unbound-name) :status nil))
```

预期 stdout：

```text
:not-found
```

## 11. 目标语法议题：不可复制为当前程序

以下保留全部能力方向，但**没有在本页采纳新语法或正式 API 名称**。这里只列需要形成合同的议题，不放伪可运行代码。

| 目标方向 | 待设计／确认的语法与合同 |
| --- | --- |
| 模块化 GC／数值／IO／Trace runtime | 核心与可选模块的装配、能力发现和性能边界；不要求 GC 活动堆热切换 |
| 新数值塔 | 大整数、精确分数及其他数值类别的字面量、提升、比较、序列化；不能延续超 i64 自动 f64 回退为精确合同 |
| 完整 continuation | call/cc 的控制边界、资源清理、动态作用域及宿主调用约束；现有尾调用/restart 不等于完整 call/cc |
| ZOS 多分派／方法组合／AMOP 风格 MOP | specializer、元类、方法组合可扩展点、反射和优化约束；**MOP 目标不构成 Common Lisp 兼容承诺** |
| 语言内文档、示例查询、Agent 修改与 MCP | 现有查询之上的编辑事务、源码身份、授权和执行边界，不先发明工具名字 |
| Zio 自举大部分模块 | 编译期／运行期模块边界、引导依赖与可验证产物；不能因自举目标恢复多个竞争语义权威 |
| 现代包管理、索引、多包仓库 | 清单与锁定、名称／版本、源码与预编译消费、目标兼容及可信来源；当前 module/require 不是完整包管理器 |
| JS/Rust/Zig 双向高层 FFI | 既有工具链合同已有 inline／foreign block 的目标设计，但当前未实现；本页不新增或改变其正式语法。Rust/Zig 接入、类型转换、所有权、回调、错误、异步和能力授权仍需分别闭合合同 |
| Windows/macOS/Linux、ARM/x86_64、嵌入式 | 平台能力声明、最小运行时、模块可用性与发行验收；目标列表不等于均已交付 |

## 12. 源码依据与验证记录

本页按既有语言参考组织，并核对了当前 [`vm/loader.rs`](../../../langs/core/src/vm/loader.rs)、[`reader/reader.rs`](../../../langs/core/src/reader/reader.rs)、[`builtins/numeric.rs`](../../../langs/core/src/builtins/numeric.rs)、[`special/zos_forms.rs`](../../../langs/core/src/special/zos_forms.rs) 和 [`CLI stdin 入口`](../../../langs/cli/src/main.rs)。相关现有合同行为可继续查 [`toolchain_contract.rs`](../../../langs/core/tests/toolchain_contract.rs)、[`vm_loader_contract.rs`](../../../langs/core/tests/vm_loader_contract.rs) 与 [`vm_condition_contract.rs`](../../../langs/core/tests/vm_condition_contract.rs)。引用测试文件表示证据位置，**不是声称本轮已运行这些测试**。

本轮先运行 `cargo build -p zio-cli`，再抽取本页全部八个 `zio` 块，在八个 fresh `target/debug/zio-cli -` 会话中分别运行：退出码均为 0，stdout 与相邻预期块逐字一致，stderr 均为空。构建保留 CLI 的两项既有 unused 警告，未改代码。本轮未运行完整合同测试、浏览器、WASI、发行安装或跨语言 benchmark；当前 VM 实跑不替代这些验收。
