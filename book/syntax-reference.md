# Zio 语法速查

本页是写程序时的语法入口；详细说明见[语言参考](language-reference.md)。目标语言与尚待确定的设计见[设计文档](../docs/README.md)，实现限制与平台可用性见[计划](../plan/README.md)，不把目标方向包装成可执行 API。

每个 `zio` 代码块都是独立程序，不依赖上一块、外部文件、额外授权或原生扩展；可逐块送入 `zio -`。每块末尾是 `println`，返回 `nil`，避免 CLI 额外打印最终值。紧随其后的 `text` 块给出预期 stdout。八组程序及输出保持原样；历史运行记录单独保存在[参考迁移记录](../plan/history/reference-notes.md#八例语法记录迁移前验收声明)，不作为这里的语言定义。

## 1. 阅读规则

本页区分可书写的语言形式与设计目标。遇到目标文档中的新能力，先阅读其语义与决策，不从目标名称猜测 reader 语法或库函数。

顶层形式依次处理；前一个形式定义的宏可供后续形式使用。整文件编译的宏阶段与普通表达式执行阶段不同，详见[宏阶段说明](language-reference.md#宏macroexpand-与-eval)。

下列仅是阅读记号，不是 reader 接受的源程序；`body...` 代表零个或多个表达式，方括号在实际程序中通常是真正的向量语法。

```text
program := expression*
call    := (head argument*)
binding := [name initializer ...]
fn      := (fn [parameter ... & rest-name] body...)
```

## 2. 词法、值与括号

详见[表达式与值](language-reference.md#表达式与值)、[数值合同](language-reference.md#数值合同)和[引用与模板](language-reference.md#引用与模板)。

| 写法 | 当前含义／边界 |
| --- | --- |
| `; 注释`、`;; 注释` | 到行尾；`#| 块注释 |#` 可跨行、可嵌套（`#|`／`|#` 对等计数），token 地位等同空白（ADR-037） |
| `nil`、`true`、`false` | 空值、布尔；**只有 nil 与 false 为假** |
| `42`、`-3`、`1.5`、`1e3` | i64 整数或 f64 浮点；超 i64 整数语法的字面量是精确的任意精度整数（ADR-028 细则） |
| `0xff`、`0X10`、`0b1010`、`1_000_000`、`0xff_ff` | 十六进制／二进制整数与 `_` 数字分组，等价于对应十进制；负号在前合法（`-0xff`）；超 i64 同样是精确 bigint（ADR-037） |
| `"text"`、`#\a`、`#\space`、`#\newline`、`#\tab` | 字符串与单个 Unicode 字符；`str` 对字符返回可读形式（`(str #\a)` 是三字符字符串 `#\a`），原始单字符字符串用 `char->string`（ADR-033，与 Clojure `(str \a)` 得 `"a"` 不同） |
| `:ready`、`name`、`'name` | 自求值关键字、变量查找、符号数据 |
| `(f x)`、`()`、`'()` | 调用、求值为 nil 的空形式、作为值的空列表；后两者不等同 |
| `[x y]`、`#(x y)` | 向量，元素会求值；不是函数调用或参数解构 |
| `{:key value}` | 映射，键和值会求值；项数必须为偶数 |
| `#{1 2 2}` | 展开到 `set`，当前是 map-backed 集合，重复项合并 |

字符串转义为 `\n`、`\r`、`\t`、`\\`、`\"`；未知转义保留反斜线与后续字符，不等于完整 JSON 转义集。缺括号、未闭合字符串、未闭合 `#|` 块注释及 quote 后缺表达式是 reader 错误。`#` 起始的 token 仅接受已知 dispatch：`#\`、`#(`、`#{`、`#'`、`#|`；其余 dispatch（含字符串 `#"`）类型化拒绝（ADR-034）。`_` 分组只能夹在数字之间：`_1`、`1_`、`1__0`、单独的 `0x` 类型化拒绝；符号内的 `_` 不受影响，`foo_bar` 仍是符号。非首位的 `#` 是符号的普通字符，如 `a#b`。没有点对：`(1 . 2)` 读作含 `.` 符号的三元素列表，此类文本与 Common Lisp 点对的打印不可区分（当前词法边界）。十六进制／二进制仅限整数、浮点文法不变；`#_` discard、`#\uxxx`、radix 字面量（`#x10`）、正则与 tagged literal 不做（ADR-037）。

**数值边界：** 整数 `+`、`-`、`*`、取负及溢出的整数除法报错，不静默回绕，也不自动提升为大整数。整数 `/` 向零截断；混入浮点转浮点，单参数 `/` 返回浮点倒数。`mod` 与 `/` 同为向零截断：`(mod -7 2)` 是 `-1`（C／Common Lisp `rem` 语义；Clojure／Scheme 的 floor `mod` 同例得 `1`，按名套用会错）。`=` 不跨整数与浮点：`(= 1 1.0)` 是 `false`，整数与浮点永不相等（与 Clojure 一致；来自 Scheme 的预期是 `true`）。`+`、`*` 至少一个参数。本页只使用 i64 范围内的整数字面量；超范围字面量可能丢精度，不应拿来模拟大整数，详见[边界记录](../plan/history/reference-notes.md#程序边界提醒)。

## 3. 求值、绑定与分支

详见[求值次序与控制流](language-reference.md#求值次序与控制流)、[绑定、作用域与变异](language-reference.md#绑定作用域与变异)。

| 形式 | 当前规则 |
| --- | --- |
| `(head arg...)` | 先 head，再从左到右实参；错误停止后续求值 |
| 向量／映射 | 向量左到右；映射每对先键后值，但各对间次序不保证 |
| `(do ...)` | 顺序执行，返回最后值；空 body 返回 nil |
| `(if test then else)` | 只执行命中分支，else 可省略 |
| `(and ...)`、`(or ...)` | 直接语法调用短路并返回操作数值；作为普通函数值传递则不短路 |
| `(cond (test body...) ... (else body...))` | **列表子句**，首个命中；不是平铺键值或向量子句 |
| `(case e v1 body1 ... (else body...))` | 测试值逐个用 `=` 比较，是数据不求值；宏展开语义，非编译期跳转表；默认子句 `(else ...)` 写最后 |
| `(cond-> e t1 f1 ...)`、`cond->>` | 测试为假只跳过自己的 form，后续步骤照常；`cond->` 插入 form 首位，`cond->>` 附加末位 |
| `(def name expr)` | 当前作用域定义；局部 def 不强制写全局 |
| `(defun name [args...] body...)`／`(defun name (args...) body...)` | **函数槽**定义（Lisp-2，ADR-044）：向量参数表可写多个子句（case-lambda，按源序首匹配）；括号参数表支持 `&optional`（initform）／`&rest`／`&key`；头位调用无视同名值绑定遮蔽 |
| `(defn name [args...] body...)` | `defun` 的永久别名：值槽定义，保留 Lisp-1 遮蔽语义（let 遮蔽头位、裸名可作值传递）；库代码主面用 defun |
| `(defvar name expr)`、`(defparameter name expr)`、`(defconstant name expr)` | CL 极性进核心：defvar 已绑定不重置；defparameter 每次重置；defconstant 名须符号。编译面 defvar 的 initform 求值后条件安装（已绑定时求值仍发生，文档化分歧） |
| `(flet ([name fn]...) body...)`、`(labels ([name fn]...) body...)` | 局部函数命名空间绑定：槽位全部预留后闭包才编译；labels 绑定体内可自递归与相互递归 |
| `#'x`、`(function x)` | 函数槽读：defun 名直读函数值；defn 名经值回退；`#'(fn ...)` 是 lambda 值；`(funcall f args...)` 调用函数值，`function?` 判别 |
| `(let [x init y init] body...)`、`let*` | **两者当前均顺序绑定**，后面的 initializer 看得到前面的绑定 |
| `(set! name expr)` | 更新最近已有绑定；名称不存在则在当前作用域建立绑定（当前规则——Scheme／CL 对未绑定名 set! 均报错） |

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

### 3.1 保留名与特殊形式优先

位于 head 位置的名字先查特殊形式表（44 名，单一来源：`langs/core/src/special/mod.rs` 的 `special_form_handler`，`is_special_form_name` 由同一张表派生）。当前规则（两面不同，均为实跑/实现核对，2026-11-10）：

| 同名定义 | AST／元循环面 | 编译面（生产路径） |
| --- | --- | --- |
| 普通函数 | 特殊形式优先：head 位按特殊形式处理，函数体只在非 head 位按值调用 | 同左（见语言参考 and/or 条目） |
| `defmacro` | 特殊形式优先，同名宏永不生效（eval 先查特殊形式表再展开宏） | **宏遮蔽特殊形式**：宏定义之后的代码，head 位同名调用按宏展开（实跑：`(defmacro and [x] 999)` 后 `(and 1 2)` 走宏并报其 arity 错误；后编译的函数体内同样遮蔽） |

44 名清单：

```text
quote  quasiquote  unquote  unquote-splicing  set!  def  defn  defun  if
do  fn  let  let*  loop  recur  defmacro  and  or  cond  module  require
export  defclass  defgeneric  defmethod  call-next-method  defpackage  try
with-handlers  restart-case  invoke-restart  find-restart  unwind-protect
condition?  signal-condition!  error!  call-cc  dynamic-wind
flet  labels  defvar  defparameter  defconstant  function
```

其中 `call-cc` 与 `dynamic-wind` 只在指令 VM（编译路径）可用，AST 面按 ADR-021 类型化拒绝而非提供第二套语义。保留名清单与实现表同步维护：改表必改本节。

## 4. quote 与 quasiquote

`'x` 等价于 `(quote x)`；反引号构造模板，`~` 求值，`~@` 拼接列表或向量。不是 Common Lisp 的逗号语法。嵌套模板按深度处理；映射允许键和值 unquote，不支持键值拼接；模板外 unquote、模板根处拼接和非序列拼接拒绝。详见[引用与模板](language-reference.md#引用与模板)。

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

详见[函数、rest 与尾位置](language-reference.md#函数rest-与尾位置)。`fn`/`defn`/`defun` 的多个 body 顺序执行；固定参数精确匹配，`& rest` 收集剩余参数为**列表**，包括空列表。函数为一等值。

**defun 双参数形态**（语法不相交二选一，ADR-044）：向量形态 `(defun name [a b] body...)`，可写多个子句 `(defun name ([a] body1) ([a b] body2))` 按 arity 首匹配，零匹配发出 `no-matching-arity` 条件；括号形态 `(defun name (a &optional b c) body...)` 支持 `&optional`（带 initform）／`&rest`／`&key`，CL lambda-list 在核心解糖。**头位解析序**（Lisp-2）：词法函数绑定（flet/labels）→ 全局函数槽（defun）→ 值回退（defn 名裸名照旧可用）→ 类型化拒绝（defun 名裸值引用报错并提示 `#'`）。函数值引用用 `#'name` 或 `(function name)`，调用用 `(funcall f ...)`，判别用 `function?`。

函数／do／let 的最后表达式、命中的 if／cond 分支末尾及 and／or 最后操作数可传递尾位置；实参、条件、initializer 不在尾位置。`loop` body 是单个表达式，多步用 `do`。**loop 的所有初值在外层环境求值**，不是 let 的顺序绑定。`recur` 只在 loop 尾位置，参数数目等于绑定数；先按旧一轮的绑定从左到右计算全部参数，再替换下一轮。不承诺函数级 recur，也不把完整 continuation 当作尾调用的同义词。

**示例 3：闭包、rest 与外层初值。**

```zio
(defun make-adder [k] (fn [x] (+ x k)))
(println ((make-adder 4) 3))
(defun collect [head & remaining] [head remaining])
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

详见[宏、macroexpand 与 eval](language-reference.md#宏macroexpand-与-eval)。过程宏接收未求值代码，返回可转回表达式的数据；展开结果再求值。`macroexpand-1` 展开最外层一次，`macroexpand` 重复最外层展开，不遍历所有子表达式；它们与 `eval` 使用会话全局环境，不捕获调用点局部变量。编译期宏不能假装拥有尚未运行的局部捕获；不要在宏展开阶段放置依赖运行期顺序的 I/O。宏定义一律写在顶层：函数体内的局部 `defmacro` 安装发生在运行期，编译面的编译期展开会在使用点类型化失败（详见语言参考"宏、macroexpand 与 eval"节）。

`syntax-rules` 当前支持有序子句、`_`、literal、列表／定长向量模式，以及列表尾部 `...` 与对应模板替换。它会重命名部分引入绑定及其引用，但自由名仍在调用环境解析，literal 也不具备完整作用域等价：**不完整卫生**，不承诺任意嵌套 ellipsis、向量重复或完整 Scheme 语义。宏体防捕获可用 `gensym`：返回进程内计数器保证唯一名的符号（可选前缀参数，默认 `G__`）；它不是 Common Lisp 的 uninterned 符号——这是 WP-07 符号身份系统下的当前差异。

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

详见[模块、命名空间与授权](language-reference.md#模块命名空间与授权)。`module` 在新作用域运行，`:export`／`export` 只导出模块自身存在的绑定，不能导出继承名。已加载模块复用注册；文件查找是宿主 loader 的事，不是语法自动扩大权限。

| 写法 | 当前含义 |
| --- | --- |
| `(require :demo.math :refer [double])` | 导入指定的公开绑定 |
| `(require '[demo.math :as math])` | 列表／向量规格糖衣（引号包裹或不包裹均可），与平铺写法等价 |
| `(require :demo.math :as math)` | **仍默认 refer 全部 exports**，并额外建立 alias map |
| `((get math :double) 3)` | alias 是关键字到值的映射，不是 `math/double` 命名空间 |
| `(demo.math/double 3)` | 从已加载模块解析公开名（**活的**，重注册立即可见），不隐式加载文件 |
| `(require :a)` 后 `(require :b)`（都导出 `x`） | 类型化 `import conflict`，不静默遮蔽；重 require 同一模块是幂等刷新 |

**示例 5：完全内存中的模块，无文件读取。**

```zio
(module :demo.syntax :export [double]
  (defun double [x] (* 2 x)))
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

详见[ZOS 对象与多分派](language-reference.md#zos-对象与多分派)。写法包括 `defclass`、`make-instance`、`slot-value`、`defgeneric`、`defmethod`；方法参数可写符号或 `(name Class)`，分派可约束多个参数。类使用 C3 继承线性化；支持 primary、`:before`、`:after`、`:around` 与 `call-next-method`。方法多步 body 使用单个 `do`，不由此推导完整 MOP 的 API。

组合概念为 around 包裹主链，before 在 primary 前，after 在 primary 后；具体继承优先级和 next-method 边界仍以对象合同为准。槽 `:accessor` 元数据**不自动安装访问函数**，任意 `:initarg` 到槽名映射也不能据此推断；示例使用同名槽关键字。`defpackage` 声明一等符号 Package（`:use [...]`／`:export [...]` 关键字子句；详见[语言参考](language-reference.md#符号-package)），不替代模块加载，不管理依赖版本。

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

详见[错误与 try/catch](language-reference.md#错误trycatch-与-finally-边界)及[同步 condition/restart](language-reference.md#同步-conditionhandlerrestart-与-cleanup)。它们分别解释错误捕获、动态处理器、恢复入口与资源清理。

| 形式 | 当前边界 |
| --- | --- |
| `(try body... (catch type handler...))` | `*error*` 是字符串；多个匹配 catch 当前源码最后的匹配子句优先 |
| `(error! 'name payload...)`／`signal-condition!` | 名称求值后为符号，payload 左到右；未恢复产生结构化 condition 错误 |
| `(with-handlers ((name handler-fn) ...) body...)` | 最近动态 handler 优先；handler 普通返回表示拒绝处理，并非恢复 |
| `(restart-case body (name [args...] body...) ...)` | 绑定本地、同步、固定参数恢复入口 |
| `(invoke-restart 'name args...)` | 非普通错误；`catch any` 不截获 restart 转移 |
| `(find-restart 'name)` | 查找当前动态入口，找不到 nil；不能恢复已经退出的计算 |
| `(unwind-protect body cleanup...)` | 正常、错误、restart 转移和受保护 recur 都清理，保留 body 结果 |
| `(dynamic-wind before thunk after)` | 进入／退出钩子；逃逸先跑被弃范围 `after`（内→外），续体重入跑 `before`（外→内），范围按激活识别 |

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

详见[查询与帮助](language-reference.md#查询与帮助)、[I/O 与宿主](language-reference.md#io-与宿主)和[JavaScript 库互操作](language-reference.md#javascript-库互操作)；交互与工具能力的设计边界见[AI 交互设计](../docs/ai-language-interaction.md)。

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

## 11. 继续阅读

大整数与精确分数、完整 continuation、AMOP 风格 MOP、自举、包管理、跨语言 FFI 和各平台目标，属于[语言地图](../docs/language-map.md)及[架构设计](../docs/zio-architecture.md)的讨论范围。本页不为它们发明字面量、API 或伪可运行示例；设计决策与实现安排分别见[ADR](../docs/adrs.md)和[计划](../plan/README.md)。模块化运行时不要求 GC 活动堆热切换。
