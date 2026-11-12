# Zio 语言参考

本章解释怎样写 Zio 表达式，以及这些形式怎样求值。语言由值、词法作用域、控制流和可观察行为定义，不由实现语言、源码目录或某次测试结果定义。

第一次阅读可先用[语法速查](syntax-reference.md)中的八个独立程序建立直觉，再按主题查阅本章。这里的示例不引入规划中的新语法：目标语言、架构与决策见[设计文档](../docs/README.md)；宿主可用性、实现限制和验收历史见[计划](../plan/README.md)及[参考迁移记录](../plan/history/reference-notes.md)。

## 表达式与值

程序是零个或多个表达式；顶层依次求值，结果为最后一个值，空程序返回 `nil`。`;` 开始行注释。非空列表 `(head arg...)` 是调用、特殊形式或宏调用；空调用列表 `()` 求值为 `nil`，但引用的空列表 `'()` 是列表值，不等同于 `nil`。

| 名义值类别 | 写法／获得方式 | 求值规则 |
| --- | --- | --- |
| 空值、布尔 | `nil`、`true`、`false` | 自求值 |
| 整数、浮点 | `42`、`-3`、`1.5`、`1e3` | 自求值；有符号 64 位整数与双精度浮点是不同类别；超出 64 位整数范围的整数字面量是精确的任意精度整数 |
| 字符串、字符 | `"hello"`、`#\a`、`#\space`、`#\newline`、`#\tab` | 自求值；字符是单个 Unicode 字符 |
| 关键字 | `:ready` | 自求值的名称值，不查找变量 |
| 符号 | `x`；作为数据写 `'x` | 未引用时按环境查找 |
| 列表、向量、映射 | `'(1 2)`、`[1 2]`／`#(1 2)`、`{:x 1}` | 列表通常是调用；向量元素与映射键值会求值 |
| 集合 | `#{1 2 2}` | reader 展开为 `(set 1 2 2)`；标准库用成员到 `true` 的映射表示，重复项合并 |
| 函数、宿主函数、宏 | `fn`、预装原语、`defmacro` | 可传递的值；宏接收未求值的形式 |
| 对象、可变字节缓冲 | ZOS 构造、`bytes` 等原语 | 对象／缓冲操作由对应接口提供，不是源码字面量 |
| future／promise、channel | `future-call`、`promise`、`chan` | 同步求值、结果交付与消息传递，见 I/O 章节 |

**只有 `nil` 与 `false` 为假。** `0`、`""`、空向量、空映射、引用的空列表都为真。集合不是另一个独立运行时值类别；`(get #{:a :b} :a)` 返回 `true`，缺项可用 `(get s item nil)`。`get` 的两参形式缺键是类型化错误（不是 `nil`）；三参形式 `(get m k default)` 才提供默认值。

字符串支持 `\n`、`\r`、`\t`、`\\`、`\"`；未知转义保留反斜线与后续字符，不宣称 JSON 的全部转义语法。未闭合字符串、缺失括号、奇数映射项及 quote 后缺少表达式是 reader 错误。映射迭代／打印的键顺序不属于语义合同，不要依赖它组织副作用。

常用字符串入口有与 Clojure 不同的当前规则：`str` 对字符返回可读形式，`(str #\a)` 是三字符字符串 `#\a`，需要原始单字符字符串用 `char->string`（ADR-033；与 Clojure `(str \a)` 得 `"a"` 不同）。`str-split`／`str-join` 分隔符在前——`(str-split "," "a,b")`、`(str-join sep s...)`（`str-join` 是变参）——与 Clojure `(split s re)`／`(join coll sep)` 参数序相反。`format` 仅支持 `{}` 位置占位与 `{{`／`}}` 字面转义。

映射与序列库入口取严格拒绝语义：`merge`／`update`／`update-in` 对非 map、缺失键／路径是类型化拒绝（Clojure 容忍 `nil` 并跳过，zio 按 `get` 缺键先例显式报错）。`sort` 无比较器时默认按 `<` 升序且稳定；`zip` 以最短集合为准；`partition` 保留尾部不足的短块（`n` 须为正整数）。

### 数值合同

全整数的 `+`、`-`、`*` 保持整数；二元／多元整数 `/` 向零截断，例如 `(/ 7 2)` 为 `3`。混入浮点时算术转为浮点；单参数 `/` 是浮点倒数，而单参数 `-` 是取负。`+`、`*` 要求至少一个参数。除零报错。`mod` 与 `/` 同为向零截断：`(mod -7 2)` 是 `-1`（C／Common Lisp `rem` 语义）；Clojure／Scheme 的 `mod` 是 floor 语义，同例得 `1`——名实不同，按当前规则使用。

整数与任意精度整数（ADR-028 细则，2026-11-07）都是精确整数类别：`integer?` 对两者为真，`bigint?` 只识别超出机器 64 位范围的表示。整数语法超出 64 位的字面量保持写入的每一位数字（精确值，不近似为浮点）；范围内字面量仍是机器整数。任意两个精确整数之间的算术、比较与 `=` 按数值精确计算（跨宽度：`(= 5 some-bigint)` 可为真）；任一操作数为任意精度整数时结果仍是任意精度整数，两个机器整数之间的溢出保持既有的类型化错误，不静默加宽。任意精度整数与浮点不混合：算术与排序都是类型错误，精确与近似的边界不静默穿越。除法与取余向零截断，与机器整数合同一致。`=` 不跨整数与浮点比较：`(= 1 1.0)` 与 `(= 1.0 1)` 都是 `false`——两者是不同类别，永不相等（与 Clojure 一致；来自 Scheme 的预期是 `true`）。`sqrt` 接受一个非负有限标量数值并返回浮点，不是张量操作。数值库入口沿用 checked／类型化纪律：`abs` 取最小 i64 的绝对值溢出报错；`bit-shift-left`／`bit-shift-right` 的移位量限 `0..=63`，越界类型化拒绝；`string->number` 解析失败是类型化拒绝，不返回 `nil`；`rand` 无参得 `[0,1)` 浮点、一参得 `[0,bound)` 浮点，`rand-int` 得 `[0,bound)` 整数，`bound ≤ 0` 类型化拒绝。有理数、复数与新字面量仍未采纳（见 ADR-028），精度损失不以文档假称精确。

显示相同不等于类别相同：浮点 `1.0` 的打印可以是 `1`。理解数值时要同时区分值与类别，不能只看打印文本。

### 相等与身份

四个谓词各管一层（本节示例均经 CLI 实跑核对，2026-11-10）：

| 谓词 | 语义 | 实跑示例 |
| --- | --- | --- |
| `eq?` | 堆单元身份：同一对象才为真；符号与关键字按拼写命中同一对象，字符串与列表每次求值都是新对象 | `(eq? 'a 'a)` → `true`；`(eq? :a :a)` → `true`；`(eq? "x" "x")` → `false`；`(eq? '(1 2) '(1 2))` → `false` |
| `eqv?` | `eq?` 之上加精确数值等价，跨机器整数与任意精度整数宽度（ADR-028） | `(eqv? 1 1)` → `true`；`(eqv? 1 1.0)` → `false`（类别不同）；`(eqv? 1 (- 0xfffffffffffffffff 0xffffffffffffffffe))` → `true`（bigint 与机器整数同值即等） |
| `equal?` | 深结构递归相等，容器逐元素、字符串逐字符 | `(equal? [1 2] [1 2])` → `true`；`(equal? '(1 (2)) '(1 (2)))` → `true`；`(equal? "x" "x")` → `true` |
| `=` | 数值对：精确数值比较，整数与浮点不跨类（见上文数值合同）；非数值对：结构比较 | `(= 1 1.0)` → `false`；`(= [1 2] [1 2])` → `true`；`(= :a :a)` → `true`；`(= "x" "x")` → `true` |

cell、package、continuation 等引用型值一律按堆单元身份参与 `eq?`/`eqv?`；Map 的键按"相等与 hash 一致"取 `=` 的语义（见 docs/language-map.md 的合同行）。

## 引用与模板

`'form` 是 `(quote form)` 的简写，返回形式对应的数据，不求值其中的符号或列表：

```lisp
'(+ 1 2)                    ;; 预期列表 (+ 1 2)，不是 3
(quote [x :ready])           ;; 向量内的 x 是符号数据
(let [x 3] `(+ ~x 1))        ;; 预期列表 (+ 3 1)
`[0 ~@(list 1 2)]            ;; 预期向量 [0 1 2]
```

反引号是 `quasiquote`，`~` 是 `unquote`，`~@` 是 `unquote-splicing`。在匹配的模板深度，`~` 求值；`~@` 将列表或向量的元素插入外围列表／向量。嵌套反引号增加深度，内层 unquote 保留为数据，直到对应深度被处理。映射模板可对键和值作 unquote，但不支持将 `~@` 当作映射键值拼接。模板外 unquote、模板根处拼接或拼接非序列值均拒绝。

## 求值次序与控制流

普通调用先求值 head，再从左到右求值实参，然后调用；错误终止后续求值。向量元素从左到右求值。映射每对键先于其值求值，但不承诺各对之间的顺序。宏的原始参数不在展开前求值；展开结果再作为表达式求值。

- `(do e1 ... en)` 顺序执行，返回最后一个值；空 `do` 返回 `nil`。
- `(if test then [else])` 只执行所选分支，无 else 且 test 为假时返回 `nil`。
- `(and ...)` 是短路特殊形式：返回首个假值，否则返回最后一个值；无参数返回 `true`。
- `(or ...)` 是短路特殊形式：返回首个真值，否则返回最后一个假值；无参数返回 `nil`。
- `cond` 接收**非空列表子句**，不是 Clojure 的平铺 test／expr 对，也不是向量子句。依次测试，执行首个命中子句的顺序 body，返回其最后值；无命中返回 `nil`。`else` 是子句首位置的特殊标记，应放最后。
- `case`（`(case e v1 body1 ... (else body...))`）展开为把 e 与各测试值逐个用 `=` 比较：测试值是数据、不求值，无匹配且无默认子句得 `nil`。它是宏展开语义，不是编译期跳转表；默认子句 `(else ...)` 写最后，与 `cond` 的默认标记一致。
- `cond->`／`cond->>`（`(cond-> e t1 f1 ...)`）把 e 依次穿入每个测试为真的 form：测试为假只跳过自己的 form，后续步骤照常执行。`cond->` 把 e 插入 form 首位，`cond->>` 附加末位。

```lisp
(cond ((< n 0) :negative)
      ((= n 0) :zero)
      (else :positive))
(and false (error "不执行"))
(or :ready (error "不执行"))
```

标准库同时定义名为 `and`／`or` 的**函数值**。直接 head 为 `and`／`or` 的语法走特殊形式；传给 `apply` 或赋给其他函数名时走普通函数，所有实参已经求值，不能短路。标准库 `and` 函数将假分支归一成 `false`，不同于特殊形式保留原假值 `nil`。

## 绑定、作用域与变异

符号查找从当前词法作用域向外；闭包保留定义处环境，不使用调用者局部变量替代它。

`(let [name init ...] body...)` 与 `(let* [name init ...] body...)` 都按顺序绑定：initializer 能引用此前绑定，但不能引用尚未建立的后续绑定；body 在新局部作用域内顺序执行。两者不是 parallel／sequential 的对立形式。

```lisp
(let [x 2 y (+ x 3)] (* x y))  ;; 预期 10；let* 同样成立
(def x 10)
(let [x 20] x)                 ;; 局部遮蔽，不改外层 x
```

绑定参数也可使用列表，但建议用向量；要求偶数个 name／init 项，name 为符号，不承诺解构语法。

`(def name expr)` 先求值 expr，再建立／替换当前作用域绑定并返回值；顶层 def 保留于会话，局部 def 不强制写入全局。`(set! name expr)` 更新最近的已有绑定；若整条环境链没有该名称，则在当前作用域创建绑定，返回新值——Scheme／CL 对 `set!` 未绑定名均报错，创建绑定是 zio 的当前规则。闭包读取和更新的是所捕获的绑定。

**双命名空间（Lisp-2，ADR-044）**：每个环境分**值槽**与**函数槽**。`(defun name …)` 写函数槽——库级命名函数的主面；`(defn name …)` 是 defun 的永久别名，写值槽（Clojure 风格）。头位为符号时按序解析：词法函数绑定（flet/labels）→ 全局函数槽 → 值槽回退 → 类型化拒绝。两个后果：**defun 名**的头位调用无视词法值绑定（`(let [f 42] (f 1))` 调用函数而非整数），裸值引用报 `unbound variable` 并提示 `#'f`；**defn 名**保持 Lisp-1 行为（let 遮蔽头位生效、裸名可作值传给 map/reduce）。函数值引用用 `#'name` 或 `(function name)`，调用用 `(funcall f …)`，判别用 `function?`。

同一局部作用域的后续 def／defn／defun 可被先前闭包引用，但**预留不等于已执行**：定义之前有外层同名绑定时读外层值；没有则报告未绑定符号，而非返回伪造的 nil。quasiquote 中匹配深度的 unquote／splicing 会执行，内部定义参与当前作用域；未激活的模板数据不会建立绑定。

**CL 极性三式**：`(defvar name expr)` 已绑定时不重置（已绑定则 initform 仍被求值但结果弃用——编译面的文档化分歧）；`(defparameter name expr)` 每次求值并重置；`(defconstant name expr)` 名须为符号。三者均写值槽，顶层语义与 def 的会话保留规则一致。

## 函数、rest 与尾位置

```lisp
(fn [x] (+ x 1))
(defun make-adder [k] (fn [x] (+ x k)))
(defun collect [first & remaining] [first remaining])
(collect 1 2 3)                ;; 预期 [1 (2 3)]
```

参数为符号列表／向量；`& rest-name` 收集多余参数为**列表**，包括空列表。固定参数要求精确个数；rest 函数至少需要固定参数个数。`fn`／`defn`／`defun` 多个 body 表达式按 `do` 顺序执行；无 body 的 `fn` 返回 `nil`。函数是一等值，可传给 `map`、`reduce`、`apply` 等库函数；库函数签名另见库参考。

**defun 双参数形态**（名字后首个元素判别，语法不相交）：**向量** `[a b]` → 单一向量参数表，或多个向量子句 `([a] body…) ([a b] body…)`＝case-lambda 多 arity（按源序首匹配，零匹配报类型化 `no-matching-arity` 含期望 arity 集）；**括号且首元素为符号** `(a &optional b &rest r)` → CL lambda-list：`&optional` 带 initform（未给实参时求值）、`&rest` 收集余参、`&key` 关键词实参（未声明的键报 `invalid-keyword-arg`）。向量形态支持解构（`{:keys …}`／`[a b & r :as all]`），括号形态不支持。`fn` 的子句/列表参数规则与 defun 向量形态一致。

**局部函数绑定**：`(flet ([name fn]…) body…)` 槽位全部预留后闭包才编译（先引后定义可读外层同名值）；`(labels ([name fn]…) body…)` 绑定体内可自递归与相互递归。两者与 let 的区别：绑定进入**函数槽**——头位调用走函数解析序，同名值绑定不遮蔽。

函数 body 的最后表达式、`do`／`let` 最后表达式、所选 `if`／`cond` 分支最后表达式以及 `and`／`or` 最后操作数可承接调用者尾位置。普通实参、测试条件和 initializer 不是尾位置。尾调用及其结果必须按语言控制流处理，而不是暴露内部控制标记。

`loop`／`recur` 提供显式重复：

```lisp
(loop [n 0 acc 0]
  (if (< n 5)
    (recur (+ n 1) (+ acc n))
    acc))                     ;; 预期 10
```

`loop` initializer 在外层环境求值，不能将 let 的顺序绑定规则直接套给它；body 要求单个表达式，多表达式使用 `do`。`recur` 必须位于 loop 的尾位置，参数个数等于 loop 绑定数；参数按旧一轮绑定从左到右求值，再一起替换下一轮值。这里的 recur 不表示函数级 recur。

## 宏、macroexpand 与 eval

过程宏 `(defmacro name [params...] body...)` 接收代码数据，在定义环境执行宏 body，返回可转回表达式的数据；展开结果在调用处求值。quasiquote 可构造展开结果。函数、对象、缓冲、future、channel 等值不能冒充源码形式。

```lisp
(defmacro twice [e] `(+ ~e ~e))
(macroexpand-1 '(twice 3))     ;; 预期 (+ 3 3)
(eval '(+ 1 2))               ;; 预期 3
```

`macroexpand-1` 只展开最外层宏调用一次；`macroexpand` 重复展开最外层直到不再是宏调用，**不递归遍历全部子表达式**。这两个函数与 `eval` 在语言会话的全局环境查找，不捕获调用点的词法局部绑定；需要的局部值应构造进数据或在被求值形式中显式绑定。

宏展开与普通表达式执行分属不同阶段。交互源码逐个处理顶层形式：前一个形式定义的宏可供后续形式使用。整文件编译则在执行模块前完成展开；所需 helper 必须已在编译环境中可用，不能依赖尚未执行的普通顶层定义。宏展开期 I/O 不等于运行期 I/O，不应依赖两阶段输出交错。

**局部 defmacro（非顶层）**：宏定义出现在函数体内时，安装发生在运行期。解释面（stage-0/交互）可以实跑（定义后调用处按运行期展开求值）；编译面在编译期展开使用点——此时宏尚未安装——类型化失败（`image save` 实跑报 `symbol not found: <宏名>`，指向使用点）。因此**宏一律定义在顶层**；需要"局部展开"效果时，用顶层宏 + 显式参数，或普通高阶函数。

编译期宏不能凭空取得运行时局部捕获。需要局部值时，应将它明确构造进代码数据，或在运行时表达式中绑定；不要以伪造的 nil 代替缺失的捕获值。

`syntax-rules` 的写法：

```lisp
(defmacro choose-first
  (syntax-rules ()
    ((_ x y) x)))
```

此处讲解的 `syntax-rules` 包含有序 pattern／template 子句、`_` 通配、符号／字面值、列表及定长向量模式、列表尾部 `...` 重复和对应模板替换。模板引入的 let／let*／loop 绑定、fn 参数及定义名称会与其引用一起改名。自由引用保持名称，在调用者环境解析；literal 匹配也不具有完整的作用域感知标识符等价。不要套用任意嵌套 ellipsis、向量重复或完整 Scheme 卫生性。

非卫生 `defmacro` 防捕获可用 `gensym`：它返回进程内计数器保证唯一名的符号（可选前缀参数，默认 `G__`）。它不是 Common Lisp 意义的 uninterned 符号——符号身份由 Package 系统管理（见[符号 Package](#符号-package)），不提供 CL 式 uninterned 语义，这是当前设计差异。

## 模块、命名空间与授权

```lisp
(module :demo.math :export [double]
  (defun double [x] (* 2 x)))
(require :demo.math :as math :refer [double])
(double 3)
((get math :double) 3)
(demo.math/double 3)
```

module body 在新词法作用域执行；`:export [names...]` 及 body 内 `(export name...)` 声明公开的**模块自身绑定**。不存在的名称、仅继承自父环境的名称不能合法导出；空导出列表公开零个名称。`export` 不是隐式导出所有定义。

require 接受点分隔模块名（符号或关键字），已加载模块复用注册／缓存；未加载时通过宿主注册的 loader 读取。前三个写法等价（ADR-024 细则规格糖衣）：

```lisp
(require :demo.math :as math :refer [double])
(require '[:demo.math :as math :refer [double]])
(require [:demo.math :as math :refer [double]])
```

一个 `require` 携带一个规格；引号包裹或不包裹的列表／向量规格与平铺写法等价，引号包裹的裸符号不是规格。`:refer [names...]` 只导入声明导出的指定绑定；**不写 :refer 时默认导入全部 exports，即使写了 :as**；`:refer []` 显式导入零个名称。`:as alias` 额外建立关键字到导出值的映射，使用 `(get alias :name)`；不要把 alias 当作 `alias/name` 命名空间——限定名与别名是两条独立通道。

**导入冲突是类型化错误**（ADR-024 细则）：导入的名字命中本作用域已有 owned 绑定时报 `import conflict`——来源是其他模块的导入或本地定义都算冲突，require 不静默改写既有代码可见的名字；需要换名用 `:as` 或收窄 `:refer`。两个例外：重新 require 同一模块是幂等刷新；本作用域的 `def`／`defn`／`defun`／`defmacro` 在导入之后建立的定义**取代**该导入，且此后的 re-require 跳过它（不覆盖本地定义）。导入显式遮蔽继承名（如内建）是正常词法遮蔽，不算冲突。冲突判定按每个环境的导入台账，随镜像编码与恢复保留。

`:refer` 导入的是**导入时的值快照**——模块重新注册后已导入的名字不变，需要新值用限定访问或重新 require。限定名 `module.name/name` 在普通环境查找失败后从已加载模块的公开绑定解析，是**活的**（每次求值重新解析，重注册立即可见），不负责隐式加载文件；未导出名对两种通道都不可见。模块 body 求值期间（注册完成之前）require 该模块——包括自引用——是类型化的循环错误；文件模块的循环加载按宿主 root 的路径栈拒绝。

文件模块只在宿主授予的 roots 下解析；标准共享装配拒绝未授权文件模块、越界路径及循环加载，失败不能污染成功缓存。导入 Zio 库不会授予任意文件、原生引擎或浏览器能力。文件 I/O 与模块 roots 是分别由宿主配置的边界，不能把模块授权等同于所有 I/O 沙箱。

### 符号 Package

```zio
(defpackage :geo :export [point line])
(def pkg (find-package :geo))
(intern pkg 'origin)
(package-lookup pkg 'point)   ; :external
(package-lookup pkg 'origin)  ; :internal
(package-lookup pkg 'absent)  ; nil
```

Package 是一等身份值（WP-07 切片 2，ADR-024 细则 2）：内容 = 名字 + intern（owned）符号集 + export 集 + use 列表（引用其他包对象）。**包不持有绑定值**——值属于环境；包管理的是符号可见性身份，与 module 的代码单元公开名职责不同，不互替。

`defpackage` 按名创建或重声明：`:use` 的每个目标必须已注册（类型化错误），`:export` 名自动 intern；重声明铸出**新的**包身份——旧对象作为值存活但不再是注册名，intern 集携行，use/export 集替换。`find-package` 查询注册名，未命中 nil。操作面：`intern`（幂等加 owned）、`package-export`（要求已 own，否则类型化错误）、`package-use`（幂等，自 use 类型化错误）、`package-name`／`package-exports`／`package-uses`／`package-lookup`／`package?`。

可见性规则：own 且导出 = `:external`，own 未导出 = `:internal`，use 的包导出 = `:inherited`，未命中 = nil；own 遮蔽继承；多个 use 包导出同名且未被遮蔽 → 类型化歧义错误（报出全部来源）。包是身份值——相等按同一堆单元（`eqv?`），不结构比较；use 列表可成环（包对象在 Gc 堆上），镜像往返保身份（同包单节点、use 环闭合）并按名注册入目标上下文。

`(in-package :name)` 切换**当前包**动态上下文（未注册类型化错误），返回该包值；`(current-package)` 查询（无则 nil）。当前包是每上下文状态：单参 `(intern 'sym)` intern 入当前包（无当前包类型化错误）；显式包参数（`(intern pkg 'sym)`）优先于动态上下文。当前包**不参与读取与值解析**——未限定符号不因当前包改写，解析次序不变（细则 1 的拼写身份边界；读取期符号携带包身份是需新细则的全链变更）。包不下载依赖、不替代模块加载。

宏阶段名称解析：模块内定义的宏，宏体自由名解析在**定义处环境**——模块内部名对宏体可见，即使未导出（宏闭包捕获模块 env）；展开产物在调用点解析——`syntax-rules` 引入名按卫生规则重命名，宏体自由名不解析到消费者的同名绑定。

## ZOS 对象与多分派

这一节讲类、实例、槽、通用函数与多参数分派的写法；更完整的对象与元对象语义见 [ZOS 设计](../docs/zos-spec.md)，不能把设计目标当作这里的可执行 API。

```lisp
(defclass Counter nil ((value :initarg :value :accessor counter-value)))
(defgeneric describe [x])
(defmethod describe ((x Counter)) (slot-value x :value))
(describe (make-instance Counter :value 7))
```

父类可为单个类或类列表，继承采用 C3 线性化。槽定义是列表，`:initarg`／`:accessor` 是元数据，不自动安装 accessor 函数；实例构造按传入关键字存槽，示例使用同名 `:value`，不能据此推断任意 initarg 映射。用 `slot-value` 读槽。方法参数可为无约束符号或 `(name ClassName)`，支持 primary、`:before`、`:after`、`:around` 方法及方法中的 `call-next-method`。around 包裹主链，before 在 primary 前执行，after 在 primary 后执行。多步方法 body 使用一个 `do`，不要套用 fn 的多 body 形式。`defpackage` 声明一等符号 Package（见[符号 Package](#符号-package)），不替代 module 的加载与授权，也不管理依赖版本。

## 错误、try／catch 与 finally 边界

```lisp
(try (/ 1 0)
  (catch division-by-zero :caught))
(try missing
  (catch any *error*))
```

try 顺序执行 body；成功返回最后结果，失败转入匹配的尾部 catch。catch type 可为符号／关键字；类别包括 `symbol-not-found`、`type-error`、`wrong-arg-count`、`division-by-zero`、通用 `error`，`any` 匹配全部。handler 有局部 `*error*` 字符串，不是结构化异常对象；无匹配则传播原错误。多个 catch 都匹配时，源码最后的匹配子句优先。try body 不承接外层尾位置，匹配 handler 的最后表达式可承接。

`invoke-restart` 产生控制转移，不是 legacy catch 的错误；即使 `catch any` 也不能截获它。所选 restart 子句自身报出的普通错误仍可被外层 catch 捕获。

**不要使用 finally 子句保障清理。** `(finally ...)` 是普通表达式，不是 try 的特殊子句。需要正常返回、错误和控制转移时都执行的清理，使用下节的 `unwind-protect`。

错误类别包括未绑定符号、不可调用值、参数个数（精确／至少／范围）、越界、类型错误、除零、非法形式、宏错误、非尾位置 recur、无 loop 的 recur，以及宿主／自定义错误。reader 错误包括 EOF、意外 token、奇数映射项、quote 缺失表达式和畸形字符串。理解错误时应区分类别、载荷与来源，不依赖错误文本中的偶然措辞。

源码错误附带可用的 source span（字节区间、行列）及注册的 source name；跨文件 require 应保留实际失败文件来源。quote／宏生成的数据不自动拥有原源码的全部位置，不能伪造精确 span。错误类别、载荷、source name／span 与此前输出是四项独立观察，不能因为最终值一致就忽略它们。

显式编译产物携带可选原始源码版本；同名文件后来更新、产物经 JSON 迁移到新会话，都不能重定位已有函数／宏的错误。没有来源元数据的旧产物保留错误类别，但不借用当前同名文件伪造精确位置。

### 完整一等续体与动态范围

`(call-cc f)` 捕获当前续体为一等值并把 `f` 应用于它。续体捕获**当前顶层 form 的剩余计算**（逐 form 装载语义的延续）：以 `(k v)` 调用时，`v` 成为该 `call-cc` 表达式的值，计算从捕获点继续；跨 form 调用时，被捕获 form 的剩余部分在调用方内完成，其值同时是调用方 form 的值，后续 form 照常执行。续体可多次调用（multi-shot）——每次调用从快照恢复，环境是共享句柄，`set!` 的效果跨调用持久；捕获前的副作用不回滚也不重跑。续体属于捕获它的运行：会话结束后调用被类型化拒绝。重入是普通执行，fuel 照常计费，预算耗尽照常终止。

- `(call-cc f)`：`f` 接收一个参数（续体）。`(k v)` 传递一个值，`(k)` 传递 `nil`，多于一个参数是结构化错误。续体不可序列化进镜像。
- 续体只能由指令 VM 捕获与恢复（ADR-021）；元循环／AST 机制面显式拒绝该形式，不提供第二套语义。
- 在 `unwind-protect` 范围内逃逸会先运行被放弃范围的 cleanup（由内向外），再从捕获点继续。

```zio
(def saved nil)
(def r (call-cc (fn [k] (do (set! saved k) 1))))
(if (= r 1) (saved 41) r)   ; resume delivers 41 into r
```

`(dynamic-wind before thunk after)` 建立带进入／退出钩子的动态范围（WP-06 切片 2，ADR-023）：`before` 求值后运行，随后执行 `thunk`，其返回值即该形式的值；`after` 在范围退出时运行。任何逃逸——错误、restart 转移、续体调用——对被放弃的范围先运行 `after`（由内向外）；经续体从范围之外重入时，对重新建立的范围运行 `before`（由外向内）。范围按激活识别：同一形式的两次激活是不同范围；在范围仍然活跃的调用点上调用续体（公共前缀）既不重跑 `before` 也不重跑 `after`。钩子是普通的一等函数值，被捕获的续体连同钩子一起在堆上存活；`before` 钩子的错误属于外围范围（此时范围尚未建立），`after` 钩子的错误同样按普通错误传播。

```zio
(def trace nil)
(def note (fn [x] (set! trace (conj trace x)) nil))
(def r (dynamic-wind
         (fn [] (note :before))
         (fn [] (call-cc (fn [c] (c :delivered))))
         (fn [] (note :after))))
trace   ; [:before :after] —— 同范围调用点不重跑钩子
```

### 同步 condition、handler、restart 与 cleanup

以下形式处理本地、同步计算中的 condition 与恢复：

- `(signal-condition! name payload...)`／`(error! name payload...)`：name 求值后必须为符号；payload 从左到右求值。未恢复时返回结构化 condition 错误，并保留信号来源。
- `(condition? value)`：判断是否为 condition 值。
- `(with-handlers ((name handler-fn) ...) body...)`：handler 按动态范围查找，最近匹配优先；函数接收一个 condition。正常返回表示拒绝处理，继续查找外层；handler 选择发生在清理和退栈之前。
- `(restart-case body (name [params...] clause-body...) ...)`：提供固定参数个数的恢复入口，最近的同名入口优先。`(invoke-restart 'name args...)` 退出至绑定入口，先清理途经的受保护范围，再执行子句；子句结果替代 body 结果。
- `(find-restart 'name)`：返回当前动态范围内可调用的恢复入口，找不到为 `nil`；退出后不能恢复已结束的计算。
- `(unwind-protect body cleanup...)`：保留 body 的结果，正常返回、错误、restart 转移和受保护的 loop `recur` 均执行 cleanup。顺序由内向外；某个 cleanup 失败仍继续其余 cleanup，原错误在前、首个 cleanup 错误附后。cleanup 使用原词法绑定与定义范围。

```zio
(restart-case
  (with-handlers ((read-failure (fn [c] (invoke-restart 'use-value 42))))
    (unwind-protect
      (error! 'read-failure "unavailable")
      (println "cleanup")))
  (use-value [value] value))
;; 输出 cleanup，结果 42
```

这里的 restart 只在其动态范围有效；它不是远程调用、进程崩溃恢复或活动栈快照。预算／取消的恢复政策由执行环境另行定义，不能仅凭存在 restart 就推断取消后可继续运行。

## I/O 与宿主

`print`／`println` 对字符串输出原内容，参数间空格，println 加换行；`prn` 输出可读表示（字符串含引号／转义）。这些调用返回 `nil`。`read-line` 去掉行尾 CR／LF，读取失败当前返回 `nil`。`slurp`、`spit`、`load` 通过宿主 I/O；`load` 顺序求值全部形式并返回最后值。宿主能力的拒绝是错误，不是静默读取宿主任意路径。

`future-call` 立即同步执行零参数函数并包装结果，错误在调用点传播；它不启动后台线程。promise 经 deliver 后可 deref，未交付时快速报错而不是等待。channel 提供同步消息队列，空队列 recv 与满的有界队列 send 可能阻塞。不能从这些名称推断并发调度、取消或不会阻塞。

浏览器会话保留自己的语言环境，输出进入浏览器 console，不是原生 stdout。浏览器没有原生 stdin、工作目录或文件写入；文件读取限已注册虚拟源码。无 stdin 时 `read-line` 返回 nil。DOM、fetch、计时器与 JS 句柄桥属于浏览器宿主能力，不属于所有 Zio 程序的隐含环境。


## 查询与帮助

```lisp
(help 'identity)                   ; 经当前 IoHost 输出帮助，返回 nil
(describe-symbol 'identity)        ; 结构化描述，不执行 identity
(apropos "unchanged" 0 20)          ; 名字或已有文档搜索，结果按名字排序
(module-exports :demo.math)         ; 只查已加载模块的 owned exports
(language-capabilities)            ; 当前 runtime/目标；remote-restart 为 false
```

`describe-symbol` 接收符号/字符串；keyword 明确查询模块命名空间。
描述包含 schema/runtime 版本、状态、种类、参数/rest、文档状态、源码修订/UTF-8
字节范围和已有示例；查无符号返回 `:status :not-found`，未加载模块返回
`:status :not-loaded`，不会隐式 `require`。函数、宏、native、特殊形式与模块共用结构。
`apropos` 返回 `{:items [...] :offset ... :next-offset ...}`；offset 非负，
limit 为 1..100，默认0/20。环境发生变化后从 offset=0 重新查询。

未知签名为 nil，不是零参数 `[]`；未标注 native 的 `:documentation` 为 `:unknown`，
可靠来源没有注释时为 `:missing`。没有模块版本/效果/授权声明时相应字段是 nil，
**不表示无需权限或无副作用**。native 的可选参数约束保留在其文档中；
`:params` 列固定必需参数，`:rest` 不是对未声明可选参数的猜测。
源码注释沿用[文档约定](../docs/libdoc-convention.md)，alias 保留原 callable 的源码修订；
缺少 span 的生成代码、布尔/nil body 或旧制品不按同名文件猜文档。
查询只查根环境；不执行目标、getter/printer、宏或示例，不加载模块。


## JavaScript 库互操作

JavaScript 互操作库包装一个嵌入式引擎（`js/new`、`js/eval`、
`js/call`、`js/invoke`、`js/get`、`js/set`、`js/on`）。跨语言边界是显式的：

- 整数在 JS 安全范围内精确；`2^53` 以上的 BigInt 精确过界为整数，绝不折叠；
  非有限数（NaN/±Infinity）按名拒绝。
- 字符串按值过界；对象与 Promise 是**不透明句柄**，带所属引擎 id，跨引擎
  使用按名拒绝；Promise 不隐式 await。
- 方法用 `js/invoke`（或包装的 `invoke`）带接收者调用，保持 `this`。
- 回调（`js/on`）同步；失败的宿主回调在 Zio 边界以名报错。
- 引擎默认没有 FS/network/process 权限；无限循环经 interrupt handler 中断、
  heap cap 经 memory limit 触发，均为具名错误且 context 事后可重用。

## 显式元循环工具

`(zio-meta-read "(+ 20 22)" "sample.zio")` 读取源码并返回语法节点向量，不执行目标程序；`(zio-meta-eval "(+ 20 22)" "sample.zio")` 求值源码，返回 42，并保留该环境中的定义。这是显式读取与观察程序的工具入口，不是一套不同的语言语义，也不会增加宿主权限。
