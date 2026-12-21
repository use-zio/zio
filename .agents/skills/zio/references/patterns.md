# Zio 标准写法（ADR-001/002/005/007/011/012/013/016）

只列 ADR 冻结的唯一主写法。每节先给规则一句话，再给最小示例。

## 1. 函数与调用（严格 Lisp-2，ADR-002 / R-CALL-01..04）

- 具名函数 `defun`，匿名 `fn`；二者都绑定**函数槽**。`defgeneric` / `defmethod` / `defmacro` / `flet` / `labels` 同样绑函数槽。
- 头位直接写名字；把函数当值传必须 `#'name`；调用值槽里的函数用 `call` / `apply`。
- `set!` 只作用于值槽，拒绝函数槽名。

```zio
(defun inc (x) (+ x 1))
(map #'inc [1 2 3])            ; 不是 (map inc …)
(let ((f (fn (x) (* x 2))))
  (call f 21))                 ; 值槽里的函数必须 call
(apply #'+ [1 2 3])            ; 最后一个实参 list/vector/nil 展开为尾参
(apply #'cons '(1 . 2))        ; → (1 . 2)
(#'(fn (x) (* x 2)) 21)        ; 头位写 #'expr 合法 → 42
(flet ((g (x) (* x 2))) (call #'g 5))   ; → 10；flet 不见自身，labels 组内互见可递归
```

- `call` 不展开任何参数；多值实参在调用边界收为主值：`(call #'+ (values 1 2))` → `1`。
- 宏值作 `call` / `apply` 的 f 被拒绝（宏不是一等函数值）；续体作 f 时 `call` 是控制转移。

## 2. 参数表：圆括号，单参数表或 多分支（R-CALL-05..07）

所有参数表（`defun` `fn` `flet` `labels` `defmacro`）一律圆括号。参数位首项是圆括号列表即进入多分支形制。

```zio
;; 单参数表：Required → &optional → &rest → &key（段序固定，错序定义期拒绝）
(defun f (a &optional b) (list a b))          ; b 缺省 nil
(defun g (a &optional (b (* a 10))) (+ a b))  ; initform 按序惰性求值，可引用前序参数
(defun h (a &rest r) (list a r))
(defun k (a &key k) (list a k))               ; (k 1 :k :v) → (1 :v)
(defun m ([x y] z) (+ x y z))                 ; 表项是绑定模式：符号 / _ / [a b] / {:keys [x y]}
(defun j (a &optional b &key k) (list a b k)) ; 首个关键字实参起进入键区

;; 多分支：按实参数量分派，固定数优先于 &rest 且与源序无关；禁 &optional / &key
(defun f ((x) x) ((x y) (+ x y)))
(defun f ((x) x) ((x &rest r) r))
(defun f (() 42) ((x) x))
```

- 多分支无匹配 → 条件 `no-matching-arity`（携带期望 arity 向量与实参个数，如 `[1 2] 3`）。
- 先按数量选分支再解构；解构不匹配直接报错，**不回退**。
- `&key` 未声明键、奇数尾、无 `&rest` 时多余位置实参 → `invalid-keyword-arg`。

## 3. 绑定与控制流（R-CTRL-01..04）

```zio
(let ((x 1) (y 2)) (+ x y))     ; 并行求值
(let* ((x 1) (y (+ x 1))) y)    ; 顺序求值
(do (println :a) (println :b) 42)          ; 唯一序列形式
(if (< n 0) 0 n)
(cond ((= n 0) :zero) ((< n 0) :neg) (t :pos))
(and (some? x) (some? y))  (or x y)        ; 短路

;; 尾递归循环：recur 并行入口、尾位跳转（TCO）
(loop ((i 0) (acc 1))
  (if (= i n) acc (recur (+ i 1) (* acc 2))))
```

- `recur` 只能在 `loop` 尾位；`loop/recur` 先求值全部实参再原子提交。
- 尾位调用是尾调用优化（ADR-007 Tier 0 尾恢复零捕获；ADR-005 尾位多值透传）。清理钩子与 `unwind-protect` 的 cleanup 非尾位。
- 真值性：仅 `nil` 与 `false` 为假。

## 4. 字面量与集合（ADR-001 / ADR-002 决定 4 / ADR-003）

```zio
'(1 2 3)          ; 表
[1 2 3]           ; 唯一 Vector
{:a 1 "b" 2}      ; 唯一 Map
#{1 2 3}          ; 唯一 Set（注意：#{ 后是类名即为对象构造，见下）
#{Point :x 1 :y 2}  ; = (make-instance Point :x 1 :y 2)
(get m :k)        ; 字段读取唯一写法；关键字不当调用头
#C(3 0.0)         ; 复数；1/2 精确有理数；0x1F 0b101 1_000
#f(inf) #f(-inf) #f(nan)   ; 非有限浮点唯一读法
```

- 集合默认不可变、结构共享；显式可变只在 ZOS 槽、`mutable-cell`、Buffer、同步原语。
- 相等三原语：`eq?` 身份、`=` 结构（与 Map/Set 哈希绑定，`(= 1 1.0)` 为假）、`==` 跨类型数值。
- `i64` 算术溢出报类型化错误，不回绕；二元除零拒绝；`(/ 0.0)` → `#f(inf)`。

## 5. 多值（ADR-005 / R-CALL-08..09）

```zio
(values 1 2 3)
(multiple-value-bind (a b) (values 1 2) (+ a b))   ; 绑定名必须是 list
(multiple-value-list (values 1 2))                   ; → (1 2)
(nth-value 1 (values 1 2))                           ; → 2
(multiple-value-call #'+ (values 1 2) (values 3 4))  ; → 10
```

- 单值上下文只取主值，零值退化为 `nil`；尾位转发不截断；`call` / `apply` / `resume` 都透传多值寄存器。

## 6. 代数效应与续体（ADR-007 / R-CTRL-09）

核心特殊形式 `(handler clause…)` 产出一等处理器值；`(with-handler h thunk)` 安装并运行 `thunk`；宏 `(handle body clause…)` 是主体首位的等义内联形。`perform` 是普通函数。

```zio
;; 一等 handler 复用 + &result 完成变换 + 局部 resume
(let ((h (handler
           (&result (v) (list :ok v))
           (:ask    ()    (resume 42))
           (:choose (a b) (list (resume a) (resume b))))))
  (with-handler h
    (fn () (let ((base (perform :ask))
                 (pick (perform :choose 1 2)))
             (+ base pick)))))            ; → ((:ok 43) (:ok 44))

;; 中止型子句：不引用 resume，先离界清理再在外侧执行，返回值即 handle 结果（跳过 &result）
(handle (perform :log "hi")
  (:log (msg) (println msg)))

;; 元子句（各至多一次，推荐顺序：&shallow / &state → &result → 操作子句 → &else）
(handler
  (&shallow)                              ; 浅处理器：命中一次后本层分派与 &result 一并卸载
  (&state ((acc 0)))                      ; 状态槽；每次安装重新求初值，每次 resume 分叉独立分支槽
  (&result (v) (list :done v))
  (&once :yield (v) (list v v))           ; 显式线性单次：任意 #'resume 别名合计至多恢复一次
  (:step (n) (resume (+ n 1)))
  (&else (op args) (list :unhandled op args)))  ; 兜底：接收原 op 与参数列表两项
```

- **效应身份三态**：关键字自求值；符号须写 `'sym`；词法标签用 `(make-effect [name])`；ZOS 实例 `(perform inst)` 首参须单参且继承内核根 `Effect`（`Condition` ⊂ `Effect`，`Error` ⊂ `Condition`），按 C3 CPL 匹配，同层取书写最前者，未命中交本层 `&else`，再向外。
- **内层 Prompt 优先**。操作选择器在构造处求值一次。
- **resume**：子句体局部函数槽自动绑定 `resume`（initform 内不可见）。`(resume)` 交付 `nil`，`(resume x y)` 交付多值；取一等续体写 `#'resume`，逃逸后用 `(call k …)` / `(apply k …)` / `(multiple-value-call #'resume producer)` 恢复；`(resume-with k thunk)` 在挂起点动态域调用零参 `thunk` 并透传完整结果；`(throw-to k err)` 在挂起点抛错；`(discard k)` 显式关闭句柄并结算清理。
- 子句参数表接受 `()` 与 `[]`，**不混入**任何续体修饰标记；传 `nil` 报 `invalid-effect-parameters`。
- **&state vs 普通 let**：`&state` 槽用 `set!` 更新，每次恢复分叉隔离；普通外层 `let` 经 `set!` 修改的变量跨分支共享、不随续体回滚。
- **四级快路径**：Tier 0 尾恢复零捕获 → Tier 1 中止零捕获 → Tier 2 `&once` / 独占段零拷贝 → Tier 3 共享段 CoW。
- 定界切片只在本会话、同堆、同线程内可跨 Fiber；跨 run / 跨 Fiber 调用报 `effect-continuation-wrong-run` / `-wrong-fiber`。
- `call-cc` 全续体仅慢路径兼容，不是设计目标；不要为它承担快路径成本。

## 7. Extent、Fluid 与清理（ADR-007 决定 4 / R-CTRL-08 / R-ERR-07）

| 用户宏 | VM Extent 双轴 | 语义 |
|---|---|---|
| `dynamic-wind` | `(:cleanup :each-exit :reentry :allow)` | 每次退出都清理，可重入 |
| `unwind-protect` | `(:cleanup :once :reentry :allow)` | 一次性清理，可重入 |
| `with-open` / `with-file` / `with-lock` / `with-transaction` | `(:cleanup :once :reentry :deny)` | 释放后重入报 `continuation-reentered-released-resource` |
| （非法） | `(:cleanup :each-exit :reentry :deny)` | 安装前报 `invalid-extent-option-combination` |

- 清理在控制越过 `handle` 边界或 `discard` 时触发；退出钩子期间禁止挂起（`cleanup-suspension-refused`）；预算耗尽（fuel / deadline / cancel）优先于用户捕获；清理错误与原错误折叠为 `WithCleanupError`，原错误在前。
- `with-file` / `with-open` 默认 `Extent(:cleanup :once :reentry :deny)`；写文件 `:atomic` 临时文件 + 原子 `rename`。
- **Fluid**：`defvar name [init]` / `defparameter name init` 定义动态变量，`binding` 临时改值；Fiber 继承创建时快照；定界切片只携带 Prompt 内绑定并叠放于目标外链；`TraceContext`、动态 `Layer` 都挂在 Fluid 链上。

## 8. 条件、重启与错误（R-ERR-05..09）

```zio
(try (/ 1 0)
  (catch division-by-zero "caught")                        ; 类别子句：消息串绑 *error*
  (catch DivisionByZero e (slot-value e :message)))        ; 类子句：e 是条件实例，:message 纯文本
(try (risky!) (catch :any e (get e :type)) (finally (release!)))  ; finally 必须最后

(with-handlers ((my-cond (fn (c) (recover c)))) (signal 'my-cond :x 1))
(restart-case (compute)
  (retry (n) (compute-with n)))          ; restart 是内部控制转移，穿透 catch
(unwind-protect (acquire!) (release!))   ; body 失败 + cleanup 失败 → 双报告，原错误在前
(error "boom")                           ; 唯一报错入口
```

- 冻结类别（十项）：`any error symbol-not-found uninitialized-binding type-error wrong-arg-count division-by-zero unhandled-effect cleanup-suspension-refused continuation-reentered-released-resource invalid-extent-option-combination`；其余名字是 **CLASS selector**（须在内核 `Error` 根下）。
- 类别与类子句按书写正序混合匹配，首个命中胜出；类匹配只接中止型错误，绑定 `eq?`-同一的原实例。
- `capability-denied` 的 catch 类别是 `error`，错误对象 `:type` 才说明是什么错。
- `find-restart` 返回的 restart、`resume`、续体本身都在**值命名空间**，调用须 `call` / `apply`。
- 诊断一律走 stderr 或 `--json` 的 `diagnostics`，绝不污染 stdout。报错码见 `errors.md`。

## 9. ZOS 对象系统（ADR-011 / R-ZOS-01..10）

```zio
(defclass Named () ())                                  ; supers 为 nil/() 表示无超类；未绑定超类名可作前向占位
(defclass Point (Named)
  ((x :init 0 :type Integer :required true)             ; :required 缺构造实参报错；:init 不满足 :required
   (y :init 0 :readonly true)                           ; 初始绑定后拒绝 set-slot! 与构造覆写
   (tag :arg nil :scope :class))                        ; :arg nil 禁传参；:scope :class 类共享槽
  (:sealed true))                                       ; 禁继承 / 禁重定义 / 禁自定义元类；固定偏移槽存储

(make-instance Point :x 1 :y 2)                          ; = #{Point :x 1 :y 2}
(slot-value p :x)                                        ; 槽不存在 → slot not found；存在未绑定 → UninitializedBinding
(set-slot! p :x 5)                                       ; 返回被写入的实例；O(1) 句柄共享，所有别名立即可见

(defgeneric area (shape))                                ; 绑定函数槽；当值传用 #'area
(defmethod area ((p Point)) (* (slot-value p :x) (slot-value p :y)))
(defmethod area :around ((p Point)) (call-next-method)) ; :before / :after / :around；标准组合 around→before→primary→after
(defmethod area :in DebugLayer ((p Point)) ...)          ; 动态 Layer：deflayer / with-layers / without-layers

(class-of p)                                             ; → Point；反射内建只收类对象，没有 find-class
(class-precedence-list Point)                            ; C3 CPL；class-slots / class-direct-superclasses / class-name

(update-class Point (Named) ((x :init 0 :type Integer) (y :init 0 :readonly true) (z :init 0))
  …migrations)          ; 事务：diff → 原子切版本指针 → 实例首次触达惰性迁移；缺迁移函数回滚
```

- 特化项只能是裸符号（`T`）或 `(param ClassName)`；畸形特化项定义期报错。
- **多分派**：CLOS 左到右参数优先（首个特化具体性不同的参数位上，实参类 CPL 更靠前者优先）；全部相同且同限定符 → 类型化冲突。
- **可见即可扩展**：`defmethod` 按名字在函数槽解析到即可追加；方法集全局共享；追加后分派缓存原子失效，在途调用保持进入时快照。
- 同名再 `defclass` 是无迁移重定义：兼容 diff 直接提交，不兼容报错并指向 `update-class`；改超类须级联重算所有子类 CPL。
- `:scope :instance` ↔ `:class` 翻转当前一律拒绝。
- 构造面由最具体定义决定：子类 `:arg nil` 封禁父类别名。
- 命名：类/协议/效应/Layer 缩写全大写 PascalCase（`IOStream`、`TCPSocket`）；函数/槽/关键字/模块路径全小写 kebab-case。
- `setf` 泛化位置与 `with-slots` 不存在。

## 10. 渐进类型（ADR-012）

- 零语法侵入：不改 Reader、不改 `defun` / `fn` / `let` / `loop`；删掉全部声明仍是合法动态 Zio。
- 模块头 `(typecheck :off|:warn|:strict)`、`(safety :strict|:boundary|:trust)`；默认 `:off` / `:boundary`。`zio test` / `zio check` / 开发 REPL / MCP 对**已写声明**的单元默认 `:warn`。
- `declare` 放模块顶层或 `defun` / `fn` / `let` / `let*` / `loop` / `flet` / `labels` 块首：`(type …)` `(ftype …)` `(returns …)` `(effects …)` `(safety …)` `(ignore …)` `(ignorable …)`；函数槽签名严格用 `#'f`，值槽用裸符号。
- 表达式级断言与窄化：`(the T expr)`。组合子：`Or ? And Not OneOf Vector List Set Map Tuple MapShape Fn`（含 `:effects`）、`Where`、`Immutable`、`Transferable`；`deftype` / `type?` / `check-type`；协议 `defprotocol` / `extend-protocol` / `satisfies?`。
- 显式闭合 `:effects` 内调用开放效应 → `open-effect-call`（E108）。
- `:sealed` 类或全槽 `:readonly` + `:type` 时编译器/JIT 可跳过迁移与动态槽表。

## 11. 模块与包（ADR-013 / ADR-014 / ADR-015）

```zio
(module app/util
  (edition 1)
  (typecheck :warn)
  (require [zio/rill :as rill]
           [./helper :refer [slugify]]
           [self/config :refer [debug?]])
  (export [double label]))
```

- 可导入文件第一形式**必须且只能**是字面模块头；拒绝包裹式、内联、嵌套或宏生成模块头；无头文件只是脚本或 REPL 输入。
- 包 `zio/rill`、模块 `zio/rill/cli`、限定成员 `cli/run` 统一 `/`；同包相对路径 `./util`、`../common`；包根锚定 `self/config`；`::kw` / `::alias/kw` 命名空间关键字。
- 默认私有，只可导出自有绑定；`:as` 绝不污染裸名；`:refer` 须显式；导入冲突类型化拒绝；循环依赖拒绝；导入导出保真函数槽、值槽与宏。
- 模块只见 Prelude、显式依赖与自身；保留根 `io` / `fs` / `net` / `test` 等由导入者 Edition 决定，项目同名模块走 `self/` 或相对路径；`zio/` 为官方扩展包空间；`(prelude :none)` / `(prelude :exclude […])` 裁剪默认绑定。
- `package.zio` 是纯数据清单（不执行用户代码）；`zio.lock`（schema 2）记录传递依赖、每包每主版本至多一份、`:edition` 门控；离线构建不联网。
- Shape 兼容层 `(shape cl|clj|scheme)`：受限标准模块，只允许别名再导出、方言宏与 prelude 遮蔽，不得改命名空间、真值性、数值塔、相等协议或 Reader。

## 12. 宏（ADR-004）

- 过程宏 `defmacro`（数据变换，用 `gensym` 防撞名）；卫生规则 `defsyntax`（自由标识符按定义模块解析）。
- 宏展开在求值/编译前独立进行，受独立展开深度与工作量预算限制；不借展开获取宿主授权。
- 宏展开期错误归因到**调用点** span，并保留展开链。
- 固定词法外语块 `#js(a b)<…>#` / `#py<…>#` / `#c<…>#`：Reader 零执行切分为 `%raw-block`，按词法绑定的 Tag Handler 展开；严禁字符串拼接 `eval`；外部编译器走 `package.zio` + Toolchain Profile，内容寻址缓存锁定入 `zio.lock`。

## 13. 测试（ADR-016）

```zio
(zio test path/to/vec_test.zio --filter "append" --json)   ; 发现 *_test.zio / *-test.zio
(zio check --json src/)                                     ; 结构化 diagnostics 到 stdout 的 JSON；警告走 stderr
```

- 标准库 `test`：`deftest`、类型化错误断言、Fixture、零依赖内联 `expect` 快照（返回值、多值、结构化输出）。
- `test/mock` 基于 ADR-007 Handler 拦截文件、网络、时钟、随机与外语效应；虚拟文件系统支持精确故障注入；可控虚拟时钟；不改业务函数签名。
- 运行器在独立上下文装载被测模块，默认全拒绝能力；每个用例绑定独立 `TaskScope`，退出时阻止新任务、取消并收割纤程、逆序清理；未关闭资源 / 未命中 mock 期望都是结构化失败。

## 14. CLI 速查

```sh
zio script.zio                                  # 脚本（无模块头）
zio version --json                              # 构建身份
zio build INPUT --target native|browser|wasm-wasi -o APP [--entry NAME]
zio image run IMAGE [--eval EXPR] [--grant-dir DIR]...
zio --step-limit N --timeout-ms N script.zio    # fuel 与墙钟分别独立生效
zio --grant argv,exit,js script.zio             # 脚本级能力；--grant-net connect=HOST:PORT,listen=…,accept=…
```

- 递归深度上限默认生效；`--step-limit` 与 `--timeout-ms` 分别记账，不互相替代；外部能力注入不是 OS 沙箱，不可信 FFI 配合进程隔离。
