# SICP 与 zio

本文面向学过或正在学《计算机程序的构造和解释》(SICP)的读者:用 SICP 的经典程序逐个检验 zio,说明哪些思想直接落地、哪些需要绕道,以及绕道的具体写法。七个检验程序(S1–S7)对应 SICP 第 1–4 章的核心技术,每个都是完整可运行的程序。

与[语法速查](syntax-reference.md)一样,本文每个 `zio` 代码块都是独立程序,可逐块送入 `zio -` 或存成文件用 CLI 运行;紧随其后的 `text` 块是实跑得到的预期 stdout,错误形态的块给出实际错误文本。本文全部示例在 2026-11-09 于基线 45e808c 的 release 构建(`cargo build --release -p zio-cli`)上逐一实跑核对。

## 1. 为什么用 SICP 检验一门语言

SICP 对"一门语言给了你什么"有一个朴素的检验标准:基本元素(数、符号、过程)、组合手段(组合式、闭包)、抽象手段(命名、高阶过程、数据抽象)。更深一层,它把**用语言自身写语言**当作最终检验——第 4 章用一个页面的 `eval`/`apply` 环解释整个语言,第 4.3 节再改造这个求值器支持非确定性。一门 Lisp 是否完备,不看特性清单,看能否用这门语言本身表达这些程序。

本文据此选了七个检验:S1 高阶过程、S2 数据导向的多重表示、S3 符号数据与求导、S4 状态与环境模型、S5 流、S6 元循环求值器、S7 非确定性求值。七个全部能在 zio 上写出并产出与教材语义一致的结果;其中 S2、S5、S6、S7 用到本文第 2 节的绕道表示。这些绕道不是权宜之计——它们本身就是 SICP 教的方法:用过程和闭包造数据,用宏造语法。

## 2. 表示对照:SICP 假设与 zio 现状

SICP 假设一台经典的 Scheme;zio 是 Clojure 谱系的 Lisp。差异集中在五处,全部有已实证的绕道写法:

| SICP 假设 | zio 现状 | 绕道方式(本文实证) |
| --- | --- | --- |
| `cons`/`car`/`cdr` 构造任意点对 | `cons` 的 cdr 必须是列表;`(cons 1 2)` 类型化拒绝;`(1 . 2)` 读作三元素列表 | 二元正规表/向量当 pair:car 取首,cadr 取第二 |
| `set-car!`/`set-cdr!` 变异结构 | 列表不可变 | 标准库 `make-cell`/`cell-get`/`cell-set!`(ADR-041);教学绕道见 2.2 |
| `delay`/`force`/`cons-stream` 特殊形式 | 标准库已提供 `delay`/`force`/`cons-stream`/`stream-car`/`stream-cdr` 与 `range-list`(ADR-041) | 教学绕道:`defmacro` + memo-proc(2.3),理解原理仍建议手写一遍 |
| `amb` 内置于求值器 | 无内置;`call-cc` 全位置可用(multi-shot,续体合同形态矩阵钉住) | CPS 显式传递成功/失败续体(S7;call-cc 版见 2.4 的已知恢复点异常) |
| 全局 `put`/`get` 操作表 | put/get 是映射上的操作,没有全局注册表 | 嵌套映射 + `set!` 持有(2.5;此项目前仍需绕道) |

标准库已内置 ADR-041 三组原语(`make-cell`/`cell-get`/`cell-set!`、`range-list`、`delay`/`force`/`cons-stream`/`stream-car`/`stream-cdr`,2026-11-09 落地)。本节保留手写绕道的原因是教学:SICP 要求你理解这些原语如何由过程与闭包构造。生产代码直接用标准库。

### 2.1 pair 与点对

zio 的表是正规表(proper list):`cons` 在表头添加元素,cdr 位置必须是列表。SICP 式的"任意点对"用二元正规表模拟——表示变了,但抽象屏障上的访问函数名可以保持不变,这恰好是 SICP 第 2 章反复强调的方法。

```zio
;; zio 的 cons:cdr 位置必须是列表(Clojure 式正规表)
(println (cons 1 (list 2 3)))
(println (car (cons 1 (list 2 3))))
(println (cdr (cons 1 (list 2 3))))

;; SICP 式 pair 用二元正规表模拟:car 取首,cadr 取第二
(defun make-pair [a b] (list a b))
(defun pair-first [p] (car p))
(defun pair-second [p] (car (cdr p)))
(def p (make-pair :n 42))
(println (pair-first p) (pair-second p))

;; 陷阱一:点对文本读作三元素列表,不是点对
(println '(1 . 2))
(println (count '(1 . 2)))

;; 陷阱二:'() 是列表值,不是 nil;SICP 式 pair? 要同时排除两种"空"
(defun pair? [x] (and (list? x) (not (nil? x)) (not= 0 (count x))))
(println (pair? (list 1 2)) (pair? '()) (pair? nil))
(println (nil? '()) (nil? nil) (eq? '() nil))
```

预期 stdout:

```text
(1 2 3)
1
(2 3)
:n 42
(1 . 2)
3
true false false
false true false
```

对 SICP 读者有三个推论。第一,`(cons 1 2)` 直接被类型化拒绝,不产生"退化对"——单独存成文件运行就是:

```zio
(cons 1 2)
```

预期 stdout:

```text
Error: type error: expected list, got number at line 1, col 1
```

第二,字面上写 `'()` 得到的是列表值而不是 `nil`,`(nil? '())` 为 `false`;而计算耗尽的表(如 `(cdr (list 1))`)正好以 `nil` 结尾。写 `pair?`、判空和递归终止条件时要区分这两种"空",上面的 `pair?` 定义把两者都排除了。第三,需要"树"之类的结构时直接用嵌套正规表表达;`nil` 不能 `car`(`(car nil)` 是类型错误),这与 SICP 对空表的用法一致。

### 2.2 可变结构:闭包 cell

SICP 用 `set-car!`/`set-cdr!` 修改数据结构来获得模块化状态;zio 的表不可变,但**绑定可变**。闭包捕获绑定 + `set!` 就是一个可变 cell——标准库的 `make-cell`(ADR-041)就是这个构件的成品;这里手写一遍以理解机制,这也是本文所有"可变数据"的基本构件(S4 的账户与局部表、S5 的 memoize、S6 的环境 frame 都用它)。

```zio
;; SICP 的可变结构(set-car!/set-cdr!)在 zio 里的等价物:
;; 闭包捕获绑定 + set! = 可变 cell
(defun make-cell [v]
  (fn [m]
    (cond ((eq? m 'get) v)
          ((eq? m 'set!) (fn [nv] (set! v nv) nv))
          (else "unknown message"))))
(def c (make-cell 10))
(println (c 'get))
((c 'set!) 42)
(println (c 'get))

;; 两个 cell 各自捕获独立绑定,互不影响
(def d (make-cell 10))
((d 'set!) 7)
(println (c 'get) (d 'get))
```

预期 stdout:

```text
10
42
42 7
```

`(c 'set!)` 返回一个修改函数,这和 SICP 的消息传递风格一致:`dispatch` 按 `m` 选出内部过程,内部过程共享被捕获的绑定。

### 2.3 惰性:宏 + memoize

标准库已有 `delay`/`force`/`cons-stream`(ADR-041)——生产代码直接用。本节仍手写一遍:宏保证 `delay` 的体不在构造时刻求值,`memo-proc` 的闭包用 `set!` 保证体只求值一次,这正是 stdlib 原语背后的机制。

```zio
;; SICP 的 delay/force 在 zio 里用宏 + 闭包 memoize 手写
(defun memo-proc [p]
  (let [ran? false result nil]
    (fn []
      (if ran? result
        (do (set! result (p)) (set! ran? true) result)))))
(defmacro delay [expr] (list 'memo-proc (list 'fn '[] expr)))
(defun force [thunk] (thunk))

(def evaluations 0)
(def slow-double
  (delay (do (set! evaluations (+ evaluations 1)) (* 2 21))))

(println "force 前 evaluations =" evaluations)
(println (force slow-double))
(println (force slow-double))
(println "force 两次后 evaluations =" evaluations)
```

预期 stdout:

```text
force 前 evaluations = 0
42
42
force 两次后 evaluations = 1
```

`delay` 必须是宏:如果写成函数,`(delay body)` 会先求值 `body`,惰性就消失了。宏展开 `(delay e)` 为 `(memo-proc (fn [] e))`,把 `e` 包进承诺体。流(S5)的 `cons-stream` 同理——cdr 位置必须是承诺。

### 2.4 非确定性与 call-cc 的现状

SICP 4.3 的经典 `amb` 求值器靠 `call/cc` 实现回溯。zio 有完整的一等续体 `call-cc`(multi-shot,见[语言参考](language-reference.md)),**全位置可用**——顶层、尾位置、实参位置、initializer 位置、嵌套表达式,恢复语义由续体合同的形态矩阵逐形态钉住(2026-11-09 修复后;本节示例 2026-11-10 全部实跑核对):

```zio
(println (+ 100 (call-cc (fn [k] (k 5)))))
```

```text
105
```

```zio
(println (let [x (call-cc (fn [k] (k 5)))] (+ x 1)))
```

```text
6
```

```zio
(defun f [] (call-cc (fn [k] (k 99) 42)))
(println (f))
```

```text
99
```

两个当前边界(实跑实证,2026-11-10):

1. **续体不能跨顶层 form 使用**:capturing 所在 form 的求值循环结束时,该续体的属主循环已退出。同一 form 内重入一切正常,把续体存到全局变量、在后续 form 里调用则不回溯。长生命的搜索过程要放在**单个 form(或单个函数调用)内完成**。
2. **嵌套跨帧回溯存在恢复点异常**:用 call-cc 写"教科书版 amb"(每个选择点 `set!` 一个回溯 thunk,失败时 `(k (amb (cdr choices)))` 重入)在两层以上选择点回溯时,跳转落地错位(恢复后值被交付到错误的续体,搜索退化为 nil 候选)。单层与单帧重入正常。 textbooks 版 amb 暂不可用,**回溯仍用 CPS**(见 S7)——CPS 恰好也是 SICP 4.3.3 分析式求值器的思路:把控制结构显式写进分析后的过程。该异常已记录(2026-11-10),待 VM 层排查后本文会补 call-cc 版 amb。

### 2.5 全局操作表:嵌套映射 + set!

SICP 3.3.3 用一张全局表格支撑数据导向编程(`put`/`get`)。zio 的 `get` 是映射上的操作,没有全局注册表;绕道方式是一张嵌套映射加 `set!` 持有——二维键 `(操作, 类型)` 对应两层映射。**此项目前仍需绕道**(操作表原语已列入整改清单,未落地);注意 ZOS 的 `defgeneric`/`defmethod` 才是数据导向派发的生产机制,本节的表格是它的教学底层。

```zio
;; SICP 3.3.3 的全局 put/get 操作表:嵌套映射 + set! 持有
(def *op-table* {})
(defun table-put [op type item]
  (set! *op-table*
        (assoc *op-table* op (assoc (get *op-table* op {}) type item))))
(defun table-get [op type]
  (get (get *op-table* op {}) type nil))

(table-put 'rectangular 'real-part (fn [z] (car z)))
(table-put 'polar 'real-part (fn [z] "m*cos(a)"))

(println ((table-get 'rectangular 'real-part) (list 3 4)))
(println ((table-get 'polar 'real-part) (list 5 0)))
(println (table-get 'rectangular 'imag-part))
```

预期 stdout:

```text
3
m*cos(a)
nil
```

注意 `get` 用的是三参形式 `(get m k default)`:两参形式缺键是类型化错误(见[语言参考](language-reference.md)),数据导向查表要显式给默认值。

## 3. 七个检验程序

以下每个程序对应 SICP 的一块核心技术,全部独立可运行、预期 stdout 经实跑核对。判定口径与教材一致:程序产出用手算或教材给定值核对。

### S1 高阶过程(SICP 1.3)

`sum` 是"对 a 到 b 之间每个数求 term 之和"的抽象——把 `term` 和 `next` 作为参数传入,就是 SICP 1.3 的核心动作。`compose`/`repeated` 展示过程作为一等值;不动点展示"过程的不动点"这一抽象,平均阻尼是 1.3.4 的经典技巧。

```zio
;; SICP 1.3 —— 高阶过程:sum 抽象、一等过程、不动点
(defun sum [term a next b]
  (if (> a b) 0 (+ (term a) (sum term (next a) next b))))
(defun inc [n] (+ n 1))
(println (sum (fn [x] x) 1 inc 10))

(defun pi-term [x] (/ 1.0 (* x (+ x 2))))
(println (* 8.0 (sum pi-term 1 (fn [x] (+ x 4)) 10000)))

;; 一等过程:compose 与 repeated 返回"过程的过程"
(defun compose [f g] (fn [x] (f (g x))))
(println ((compose inc (fn [x] (* x x))) 6))
(defun repeated [f n]
  (fn [x]
    (loop [i 0 acc x]
      (if (= i n) acc (recur (+ i 1) (f acc))))))
(println ((repeated inc 3) 5))

;; 1.3.3 不动点:求 x ↦ 1 + 1/x 的不动点(黄金比)
(def tolerance 0.00001)
(defun fixed-point [f guess]
  (let [next (f guess)]
    (if (< (abs (- guess next)) tolerance) next
        (fixed-point f next))))
(println (fixed-point (fn [x] (+ 1.0 (/ 1.0 x))) 1.0))

;; x ↦ 1000/x 直接迭代会震荡,用平均阻尼抑制(1.3.4 的技巧)
(defun average-damp [f] (fn [x] (/ (+ x (f x)) 2.0)))
(println (fixed-point (average-damp (fn [x] (/ 1000.0 x))) 10.0))
```

预期 stdout:

```text
55
3.141392653591793
37
8
1.6180327868852458
31.622776601683793
```

π 近似(3.14139…)与黄金比(1.61803…)与教材一致。注意 `x ↦ 1000/x` 不加阻尼会在 10 和 100 之间永远震荡,程序不会终止——平均阻尼把相邻两次迭代平均后才收敛到 √1000 ≈ 31.62。

### S2 数据抽象与数据导向编程(SICP 2.1/2.4)

上半是有理数:构造函数约分并把符号放进分子,外部只见 `numer`/`denom`——抽象屏障。下半是数据导向:操作表用 §2.5 的嵌套映射实现,`install-*` 包注册各表示的方法,`apply-generic` 按数据的类型标签分派。

```zio
;; SICP 2.1/2.4 —— 有理数数据抽象 + 数据导向操作表
(defun cadr2 [x] (car (cdr x)))
(defun gcd [a b] (if (= b 0) a (gcd b (mod a b))))

;; 2.1.1 有理数:构造时约分并把符号放进分子
(defun make-rat [n d]
  (let [g (gcd (abs n) (abs d))]
    (if (< d 0) (list (- (/ n g)) (- (/ d g))) (list (/ n g) (/ d g)))))
(defun numer [x] (car x))
(defun denom [x] (cadr2 x))
(defun add-rat [x y]
  (make-rat (+ (* (numer x) (denom y)) (* (numer y) (denom x)))
            (* (denom x) (denom y))))
(defun print-rat [x] (println (numer x) "/" (denom x)))
(print-rat (add-rat (make-rat 1 2) (make-rat 1 3)))
(print-rat (make-rat -1 2))
(print-rat (add-rat (make-rat 1 2) (make-rat -1 2)))

;; 2.4.3 数据导向:二维操作表(操作 × 类型),install 包注册方法
(def *op-table* {})
(defun put-op [op type item]
  (set! *op-table* (assoc *op-table* op (assoc (get *op-table* op {}) type item))))
(defun get-op [op type] (get (get *op-table* op {}) type nil))
(defun attach-tag [tag c] (cons tag c))
(defun type-tag [d] (car d))
(defun contents [d] (cdr d))
(defun apply-generic [op & args]
  (let [proc (get-op op (type-tag (first args)))]
    (if proc (apply proc args) "no method for this type")))

(defun install-rectangular-package []
  (put-op 'real-part 'rectangular (fn [z] (car (contents z))))
  (put-op 'imag-part 'rectangular (fn [z] (cadr2 (contents z))))
  'done)
(defun install-polar-package []
  (put-op 'real-part 'polar (fn [z] "m*cos(a)"))
  (put-op 'magnitude 'polar (fn [z] (car (contents z))))
  'done)
(install-rectangular-package)
(install-polar-package)

(defun make-from-real-imag [r i] (attach-tag 'rectangular (list r i)))
(defun make-from-mag-ang [m a] (attach-tag 'polar (list m a)))
(println (apply-generic 'real-part (make-from-real-imag 3 4)))
(println (apply-generic 'magnitude (make-from-mag-ang 5.0 0.0)))
(println (apply-generic 'imag-part (make-from-mag-ang 5.0 0.0)))
```

预期 stdout:

```text
5 / 6
-1 / 2
0 / 1
3
5
no method for this type
```

`-1 / 2` 与 `0 / 1` 检验构造函数的归一;`no method for this type` 是 `apply-generic` 在操作表查不到方法时的行为——`'imag-part` 只对 rectangular 安装过。`& args` 收集剩余实参为列表,`apply proc args` 把它们一次性交给方法。

### S3 符号数据:求导器(SICP 2.3.2)

`quote` 让"表达式"成为可操作的数据;`deriv` 对引用的表达式递归求导,`make-sum`/`make-product` 顺便化简。这是"数据即程序"的第一课,也是 S6 元循环求值器的热身。

```zio
;; SICP 2.3.2 —— 符号数据:对"引用的表达式"求导
(defun pair? [x] (and (list? x) (not (nil? x)) (not= 0 (count x))))
(defun variable? [e] (symbol? e))
(defun same-variable? [v1 v2] (and (symbol? v1) (symbol? v2) (eq? v1 v2)))
(defun sum? [e] (and (pair? e) (eq? (car e) '+)))
(defun addend [e] (car (cdr e)))
(defun augend [e] (car (cdr (cdr e))))
(defun product? [e] (and (pair? e) (eq? (car e) '*)))
(defun multiplier [e] (car (cdr e)))
(defun multiplicand [e] (car (cdr (cdr e))))

;; 构造函数顺便化简(2.3.2 的 a.~d. 规则)
(defun make-sum [a1 a2]
  (cond ((and (number? a1) (= a1 0)) a2)
        ((and (number? a2) (= a2 0)) a1)
        (else (list '+ a1 a2))))
(defun make-product [m1 m2]
  (cond ((or (and (number? m1) (= m1 0)) (and (number? m2) (= m2 0))) 0)
        ((and (number? m1) (= m1 1)) m2)
        ((and (number? m2) (= m2 1)) m1)
        (else (list '* m1 m2))))

(defun deriv [exp var]
  (cond ((number? exp) 0)
        ((variable? exp) (if (same-variable? exp var) 1 0))
        ((sum? exp) (make-sum (deriv (addend exp) var) (deriv (augend exp) var)))
        ((product? exp) (make-sum
                         (make-product (deriv (multiplier exp) var) (multiplicand exp))
                         (make-product (multiplier exp) (deriv (multiplicand exp) var))))
        (else "unknown expression type")))

(println (deriv '(+ x 3) 'x))
(println (deriv '(* x y) 'x))
(println (deriv '(* (* x y) (+ x 3)) 'x))
```

预期 stdout:

```text
1
y
(+ (* y (+ x 3)) (* x y))
```

第三行与教材 `d/dx(x·y·(x+3))` 的化简结果逐字符一致。这里 `pair?` 用 §2.1 的定义——被求导的表达式只会是引用的列表,但定义本身要经得起两种"空"。

### S4 状态与环境模型(SICP 3.1/3.3)

`make-withdraw` 的两次调用产生**独立**的 `balance` 绑定——这是环境模型:每次调用创建新 frame,闭包捕获各自的 frame。`make-account` 再加一层:消息传递选出内部过程,内部过程共享同一个 `balance`。

```zio
;; SICP 3.1/3.3 —— 状态、赋值与环境模型
(defun make-withdraw [balance]
  (fn [amount]
    (if (>= balance amount)
      (do (set! balance (- balance amount)) balance)
      "Insufficient funds")))
(def w1 (make-withdraw 100))
(println (w1 30))
(println (w1 80))
(def w2 (make-withdraw 100))
(println (w2 50))

;; 消息传递:dispatch 按 m 选出内部过程,内部过程共享 balance
(defun make-account [balance]
  (let [withdraw (fn [amount]
                   (if (>= balance amount)
                     (do (set! balance (- balance amount)) balance)
                     "Insufficient funds"))
        deposit (fn [amount]
                  (set! balance (+ balance amount))
                  balance)
        dispatch (fn [m]
                   (cond ((eq? m 'withdraw) withdraw)
                         ((eq? m 'deposit) deposit)
                         (else "unknown request")))]
    dispatch))
(def acc (make-account 100))
(println ((acc 'withdraw) 40))
(println ((acc 'deposit) 25))
(println ((acc 'withdraw) 100))

;; 3.1.3 闭包共享内部状态:累加器
(defun make-accumulator [total]
  (fn [n] (set! total (+ total n)) total))
(def a1 (make-accumulator 10))
(println (a1 5) (a1 10))

;; 3.3.3 局部表:闭包捕获可变映射 = 对象的内部状态
(defun make-table []
  (let [local-table {}]
    (fn [m]
      (cond ((eq? m 'lookup) (fn [k] (get local-table k nil)))
            ((eq? m 'insert!) (fn [k v] (set! local-table (assoc local-table k v)) 'ok))
            (else "unknown")))))
(def tbl (make-table))
((tbl 'insert!) :key1 42)
(println ((tbl 'lookup) :key1))
(println ((tbl 'lookup) :missing))
```

预期 stdout:

```text
70
Insufficient funds
50
60
85
Insufficient funds
15 25
42
nil
```

`w1` 取到 70 后余额不足,而 `w2` 从头开始是 50——两次 `make-withdraw` 调用的 frame 互不可见,这正是 SICP 3.1 要的环境模型语义。`make-table` 演示了"对象 = 闭包捕获的可变状态"这一通用模式,是 S6 环境的直接预演。

### S5 流与素数筛(SICP 3.5)

用 §2.3 的 `delay` 加一个 `cons-stream` 宏,zio 就有了 SICP 3.5 的全部流装备。`cons-stream` 的 cdr 位置是承诺,`sieve` 因此可以对无限表工作;`memo-proc` 保证每个格子至多求值一次,没有 memoize 的筛会指数级重算。

```zio
;; SICP 3.5 —— 在急切求值的 zio 上手写惰性流
(defun memo-proc [p]
  (let [ran? false result nil]
    (fn []
      (if ran? result
        (do (set! result (p)) (set! ran? true) result)))))
(defmacro delay [expr] (list 'memo-proc (list 'fn '[] expr)))
(defmacro cons-stream [a b] (list 'list a (list 'memo-proc (list 'fn '[] b))))
(defun stream-car [s] (car s))
(defun stream-cdr [s] ((car (cdr s))))

(defun stream-ref [s n]
  (if (= n 0) (stream-car s) (stream-ref (stream-cdr s) (- n 1))))
(defun stream-map [f s]
  (if (nil? s) nil
      (cons-stream (f (stream-car s)) (stream-map f (stream-cdr s)))))
(defun stream-filter [p s]
  (cond ((nil? s) nil)
        ((p (stream-car s)) (cons-stream (stream-car s) (stream-filter p (stream-cdr s))))
        (else (stream-filter p (stream-cdr s)))))

;; 3.5.1 正整数流与素数筛(3.5.2)
(defun int-gen [n] (cons-stream n (int-gen (+ n 1))))
(def integers (int-gen 1))
(println (stream-ref integers 0) (stream-ref integers 999))
(defun sieve [s]
  (cons-stream (stream-car s)
               (sieve (stream-filter (fn [x] (not= 0 (mod x (stream-car s)))) (stream-cdr s)))))
(def primes (sieve (int-gen 2)))
(println (stream-ref primes 0) (stream-ref primes 9) (stream-ref primes 99))

;; 3.5.2 隐式定义的 fibs
(defun fib-gen [a b] (cons-stream a (fib-gen b (+ a b))))
(def fibs (fib-gen 0 1))
(println (stream-ref fibs 10))

;; 逐元素相加:整数流加上自己右移一位 = 2,4,6,...
(defun add-streams [s1 s2]
  (cons-stream (+ (stream-car s1) (stream-car s2))
               (add-streams (stream-cdr s1) (stream-cdr s2))))
(println (stream-ref (add-streams integers (stream-cdr integers)) 5))
```

预期 stdout:

```text
1 1000
2 29 541
55
13
```

`stream-ref primes 99` 的 541 是第 100 个素数,与教材一致。流的表示是 `[head memo-thunk]` 二元正规表(§2.1 的绕道),`stream-cdr` 强制 thunk;`nil?` 判空依赖计算耗尽的表以 `nil` 结尾这一事实(§2.1 陷阱二)。

### S6 元循环求值器(SICP 4.1)——重点

SICP 的核心论断在这里兑现:`eval`/`apply` 两个函数构成的环,就是一门语言的语义核心。下面的程序用 zio 写一个解释 zio 子集(quote/if/fn/def/set!/do/cond + 调用)的求值器——递归、高阶函数、闭包与 `set!` 在被解释的语言里全部闭环。

**环境模型。** frame 是闭包捕获的可变映射,沿 parent 链查找与赋值:

```zio
;; ── 环境模型:frame = 闭包捕获的可变映射,沿 parent 链查找与赋值
(defun make-env [parent]
  (let [bindings {}]
    (fn [m]
      (cond ((eq? m 'lookup) (fn [v] (get bindings v '*unbound*)))
            ((eq? m 'has?) (fn [v] (not (eq? (get bindings v '*unbound*) '*unbound*))))
            ((eq? m 'define!) (fn [v val] (set! bindings (assoc bindings v val)) 'ok))
            ((eq? m 'parent) parent)
            (else "unknown env message")))))
(defun env-lookup [env var]
  (cond ((nil? env) "unbound variable")
        ((not (eq? ((env 'lookup) var) '*unbound*)) ((env 'lookup) var))
        (else (env-lookup (env 'parent) var))))
(defun env-has? [env var]
  (cond ((nil? env) false)
        (((env 'has?) var) true)
        (else (env-has? (env 'parent) var))))
(defun env-define! [env var val] ((env 'define!) var val))
(defun env-set! [env var val]
  (cond ((nil? env) "cannot set unbound variable")
        (((env 'has?) var) ((env 'define!) var val))
        (else (env-set! (env 'parent) var val))))

;; 一个 frame,两个持有者:一方 set!,另一方 lookup 立即可见
(def frame (make-env nil))
(env-define! frame 'bal 100)
(def read-bal (fn [] (env-lookup frame 'bal)))
(def spend (fn [amt] (env-set! frame 'bal (- (env-lookup frame 'bal) amt))))
(println (read-bal))
(spend 40)
(println (read-bal))
;; 子环境沿 parent 链查到父 frame 的绑定
(def child (make-env frame))
(println (env-lookup child 'bal))
```

预期 stdout:

```text
100
60
60
```

`make-env` 每次调用创建一个新 frame;`set!` 重新绑定 `let` 捕获的 `bindings`,同一 frame 的所有持有者看到彼此的修改——SICP 环境模型里"frame 是可变对象"由"闭包捕获可变绑定"实现(§2.2);子环境的 `env-lookup` 沿 parent 链查到父 frame 的 `bal`。

**eval/apply 闭环。** 完整程序(环境模型部分与上面相同,为可独立运行而原样重复):

```zio
;; SICP 4.1 —— 元循环求值器:用 zio 写一个解释 zio 子集的 eval/apply
(defun cadr [x] (car (cdr x)))
(defun caddr [x] (car (cdr (cdr x))))
(defun cadddr [x] (car (cdr (cdr (cdr x)))))
(defun pair? [x] (and (list? x) (not (nil? x)) (not= 0 (count x))))

;; ── 环境模型:frame = 闭包捕获的可变映射,沿 parent 链查找与赋值
(defun make-env [parent]
  (let [bindings {}]
    (fn [m]
      (cond ((eq? m 'lookup) (fn [v] (get bindings v '*unbound*)))
            ((eq? m 'has?) (fn [v] (not (eq? (get bindings v '*unbound*) '*unbound*))))
            ((eq? m 'define!) (fn [v val] (set! bindings (assoc bindings v val)) 'ok))
            ((eq? m 'parent) parent)
            (else "unknown env message")))))
(defun env-lookup [env var]
  (cond ((nil? env) "unbound variable")
        ((not (eq? ((env 'lookup) var) '*unbound*)) ((env 'lookup) var))
        (else (env-lookup (env 'parent) var))))
(defun env-has? [env var]
  (cond ((nil? env) false)
        (((env 'has?) var) true)
        (else (env-has? (env 'parent) var))))
(defun env-define! [env var val] ((env 'define!) var val))
(defun env-set! [env var val]
  (cond ((nil? env) "cannot set unbound variable")
        (((env 'has?) var) ((env 'define!) var val))
        (else (env-set! (env 'parent) var val))))

;; ── eval:按形式的头分派(SICP 4.1.1)
(defun self-evaluating? [exp]
  (or (number? exp) (string? exp) (eq? exp true) (eq? exp false)))
(defun tag-of [exp] (if (pair? exp) (car exp) nil))
(defun eval-sequence [exps env]
  (cond ((nil? exps) nil)
        ((nil? (cdr exps)) (eval-exp (car exps) env))
        (else (do (eval-exp (car exps) env) (eval-sequence (cdr exps) env)))))
(defun eval-cond [clauses env]
  (cond ((nil? clauses) nil)
        ((eq? (car (car clauses)) 'else) (eval-sequence (cdr (car clauses)) env))
        ((eval-exp (car (car clauses)) env) (eval-sequence (cdr (car clauses)) env))
        (else (eval-cond (cdr clauses) env))))
(defun eval-define [exp env]
  (cond ((pair? (cadr exp))   ; (def (f x) body...) 是函数糖
         (env-define! env (car (cadr exp))
                      (list 'closure (cdr (cadr exp)) (cdr (cdr exp)) env))
         'defined)
        (else (env-define! env (cadr exp) (eval-exp (caddr exp) env)))))
(defun eval-list [exps env]
  (if (nil? exps) nil (cons (eval-exp (car exps) env) (eval-list (cdr exps) env))))
(defun eval-exp [exp env]
  (cond ((self-evaluating? exp) exp)
        ((symbol? exp) (env-lookup env exp))
        ((eq? (tag-of exp) 'quote) (cadr exp))
        ((eq? (tag-of exp) 'if)
         (if (eval-exp (cadr exp) env)
             (eval-exp (caddr exp) env)
             (eval-exp (cadddr exp) env)))
        ((eq? (tag-of exp) 'fn)
         (list 'closure (params-to-list (cadr exp)) (cdr (cdr exp)) env))
        ((eq? (tag-of exp) 'def) (eval-define exp env))
        ((eq? (tag-of exp) 'set!) (env-set! env (cadr exp) (eval-exp (caddr exp) env)))
        ((eq? (tag-of exp) 'do) (eval-sequence (cdr exp) env))
        ((eq? (tag-of exp) 'cond) (eval-cond (cdr exp) env))
        ((pair? exp)
         (meta-apply (eval-exp (car exp) env) (eval-list (cdr exp) env)))
        (else "unknown expression type")))

;; ── apply:closure 扩展环境,primitive 交给底层 apply(SICP 4.1.4)
(defun params-to-list [p] (if (vector? p) (apply list p) p))
(defun bind-params [params args env]
  (cond ((nil? params) 'ok)
        (else (do (env-define! env (car params) (car args))
                  (bind-params (cdr params) (cdr args) env)))))
(defun meta-apply [proc args]
  (cond ((and (pair? proc) (eq? (car proc) 'primitive)) (apply (cadr proc) args))
        ((and (pair? proc) (eq? (car proc) 'closure))
         (let [new-env (make-env (cadddr proc))]
           (bind-params (cadr proc) args new-env)
           (eval-sequence (caddr proc) new-env)))
        (else "unknown procedure type")))

;; ── 全局环境与原语表(SICP 4.1.4)
(defun setup-env []
  (let [env (make-env nil)]
    (env-define! env 'car (list 'primitive car))
    (env-define! env 'cdr (list 'primitive cdr))
    (env-define! env 'cons (list 'primitive cons))
    (env-define! env 'list (list 'primitive list))
    (env-define! env 'nil? (list 'primitive nil?))
    (env-define! env 'number? (list 'primitive number?))
    (env-define! env 'symbol? (list 'primitive symbol?))
    (env-define! env 'string? (list 'primitive string?))
    (env-define! env 'eq? (list 'primitive eq?))
    (env-define! env 'equal? (list 'primitive equal?))
    (env-define! env 'not (list 'primitive not))
    (env-define! env '+ (list 'primitive +))
    (env-define! env '- (list 'primitive -))
    (env-define! env '* (list 'primitive *))
    (env-define! env '= (list 'primitive =))
    (env-define! env 'apply (list 'primitive apply))
    env))

;; ── 跑被解释的程序:递归、高阶、闭包 + set! 全部闭环
(defun run-meta []
  (let [ge (setup-env)]
    (eval-exp '(def (fact n) (if (= n 1) 1 (* n (fact (- n 1))))) ge)
    (println (eval-exp '(fact 10) ge))
    (eval-exp '(def (twice f x) (f (f x))) ge)
    (println (eval-exp '(twice (fn [x] (+ x 10)) 5) ge))
    (eval-exp '(def (make-acc bal)
                 (fn [m]
                   (cond ((eq? m 'withdraw) (do (set! bal (- bal 40)) bal))
                         ((eq? m 'balance) bal)
                         (else "unknown")))) ge)
    (eval-exp '(def acc (make-acc 100)) ge)
    (println (eval-exp '(acc 'withdraw) ge))
    (println (eval-exp '(acc 'withdraw) ge))
    (println (eval-exp '(acc 'balance) ge))))
(run-meta)
```

预期 stdout:

```text
3628800
25
60
20
20
```

逐项解读这个闭环:

- `(fact 10)` = 3628800:`meta-apply` 遇到 closure 就"用 `make-env` 扩展环境、绑定参数、`eval-sequence` 执行 body",被解释语言里的递归经由 `env-lookup` 在全局环境里找到 `fact` 自己——SICP 4.1.1 的全部机制。
- `(twice (fn [x] (+ x 10)) 5)` = 25:高阶函数在元语言内部传递,`fn` 求值为 closure(三元组:参数表、body、定义时环境)。
- 账户部分是环境模型的关键验证:`make-acc` 的参数 `bal` 在 `make-acc` 调用时创建的 frame 里;`(fn [m] ...)` 的 closure 捕获那个 frame;两次 `(acc 'withdraw)` 的 `set!` 沿 parent 链找到**同一个** `bal`(100 → 60 → 20),`(acc 'balance)` 读到 20。闭包 + 可变 frame 的语义在被解释的语言里重现——`eval`/`apply` 环闭合。

zio 自己的 `fn` 参数表是向量,所以元实现里有 `params-to-list` 这样的适配;这本身就是"两种语言相遇"的真实痕迹,教材的 Scheme 版没有这一步。读懂这段程序后,惰性求值器、amb 求值器(S7 的 CPS 就是它的手工版)都只是 `eval-exp` 的变体——这是 SICP 第 4 章的教学路径,在 zio 上完全可行。

### S7 非确定性求值:CPS 版 amb(SICP 4.3)

SICP 4.3 给求值器加 `(amb e1 e2 ...)`:尝试每个候选,失败就回溯。§2.4 说明 call-cc 版 amb 在嵌套跨帧回溯时有已知恢复点异常,所以这里用**显式 CPS**:每个选择点把"成功续体"和"失败续体"作为普通函数参数传递。`amb-cps` 把候选表交给 `succeed`;`succeed` 拿到值后返回一个"期望 fail 续体"的函数,拒绝时沿 fail 回溯到其余候选——这正是 4.3.3 分析式求值器的思想,不需要底层跳转,也是教材建议的正式路径。

```zio
;; SICP 4.3 —— 非确定性求值:显式 CPS 续体传递(不经 call-cc)
(defun range-l [a b] (if (> a b) nil (cons a (range-l (+ a 1) b))))

;; amb:给 succeed 当前候选;若被拒绝,沿 fail 续体回溯到其余候选
(defun amb-cps [choices succeed fail]
  (if (nil? choices)
    (fail)
    ((succeed (car choices)) (fn [] (amb-cps (cdr choices) succeed fail)))))
(defun require-cps [p succ fail] (if p (succ) (fail)))

;; 第一解:1..20 内的勾股三元组 a² + b² = c²
(defun solve-c [a b fail-b]
  (amb-cps (range-l 1 20)
           (fn [c]
             (fn [fail-c]
               (require-cps (= (+ (* a a) (* b b)) (* c c)) (fn [] [a b c]) fail-c)))
           fail-b))
(defun solve-b [a fail-a]
  (amb-cps (range-l 1 20)
           (fn [b] (fn [fail-b] (solve-c a b fail-b)))
           fail-a))
(defun solve []
  (amb-cps (range-l 1 20)
           (fn [a] (fn [fail-a] (solve-b a fail-a)))
           (fn [] "no solution")))
(println (solve))

;; 穷举全部解:成功后不返回,继续调用 fail-c 走完整个搜索树
(def *solutions* 0)
(defun all-c [a b fail-b]
  (amb-cps (range-l 1 20)
           (fn [c]
             (fn [fail-c]
               (require-cps (= (+ (* a a) (* b b)) (* c c))
                            (fn [] (do (set! *solutions* (+ *solutions* 1)) (fail-c)))
                            fail-c)))
           fail-b))
(defun all-b [a fail-a]
  (amb-cps (range-l 1 20)
           (fn [b] (fn [fail-b] (all-c a b fail-b)))
           fail-a))
(defun solve-all []
  (amb-cps (range-l 1 20)
           (fn [a] (fn [fail-a] (all-b a fail-a)))
           (fn [] "counting done")))
(println (solve-all) "solutions=" *solutions*)
```

预期 stdout:

```text
[3 4 5]
counting done solutions= 12
```

`[3 4 5]` 是深度优先顺序的第一个勾股三元组;1..20 内共 12 组(含 a、b 交换的排列)。穷举版的关键在 `all-c`:成功后**不返回**,继续调用 `fail-c`,把整个搜索树走完——"失败"成了枚举的引擎。CPS 的每一层调用都是尾调用,zio 的函数级尾调用实测 200 万层不增长宿主栈,所以数千层深的续体链可以放心跑。

## 4. SICP 章节对照总表

| SICP 章 | 主题 | zio 状态 |
| --- | --- | --- |
| 1 构造抽象过程 | 高阶过程、递归与迭代、尾调用 | **完备**:S1 通过;函数级尾调用实测 200 万层零栈耗 |
| 2 构造数据抽象 | pair 闭包性质、数据导向、符号数据 | **可表达(绕道)**:正规表替代点对(§2.1),S2/S3 通过 |
| 3 模块化、状态与流 | `set!`、环境模型、可变数据、流 | **完备**:标准库 cell/stream 原语(ADR-041)+ 绕道手写(§2.2/2.3 教学),S4/S5 通过 |
| 4 元语言抽象 | 元循环求值器、amb、惰性求值器 | **可表达**:S6 完整闭环;call-cc 全位置可用,但教科书版 amb 有已知恢复点异常(§2.4),回溯仍走 CPS(S7) |
| 5 寄存器机器 | 显式控制求值器、尾调用 | TCO 已实测;机器模拟器未检验——机制上闭包 + 数据结构(§2.2)足以表达 |

第 2、3 章的"绕道"不改变可表达性,只改变表示风格:原位变异由"纯函数变换出新表"替代。这是 Clojure 谱系的一贯取舍,SICP 的抽象屏障方法恰好是应对它的正确工具。

## 5. 学习路径建议

1. **先建立手感**(§2 的四个小程序,每个几分钟):2.1 体会正规表与两种"空",2.2 体会闭包 cell,2.3 体会宏 + memoize,2.5 体会操作表。改动建议:给 `make-cell` 加 `'update!` 消息,给 `table-put` 加撤销。
2. **按顺序跑 S1–S5**,每跑一个改一处:S1 里把 `sum` 换成 `product` 写出 `factorial`;S2 里给 polar 包补全 `imag-part`;S3 里加幂规则(`(** b n)`);S4 里给 `make-account` 加密码参数;S5 里把素数筛换成 π 级数流(3.5.3)。
3. **精读 S6**。这是 zio 的强项所在——语义自举能力:整门语言的语义核心(`eval`/`apply` 环 + 环境)用这门语言自己写出来,约百行。动手扩展:给被解释的语言加 `let`(参照 SICP 4.1.1 的派生表达方式)、加 `display` 原语、让 `fact` 不经 `def` 直接用 `fn` 递归(思考为什么做不到,再读 4.1.5/4.1.6)。
4. **S7 之上做 SICP 4.3 的 multiple-dwellings**:照 `solve-b`/`solve-c` 的形状多加几个 `amb` 选择点与 `require` 约束即可。
5. **记住当前边界**:标准库已有 cell/stream 原语组(ADR-041),可变结构与惰性直接用;`call-cc` 全位置可用,但续体不能跨顶层 form 使用、教科书版 call-cc amb 有已知恢复点异常(§2.4)——回溯仍走 CPS。全局 put/get 操作表仍需绕道(§2.5),生产的数据导向派发用 ZOS `defgeneric`/`defmethod`。

一条主线贯穿本文:SICP 教的不是 Scheme 的语法,而是"语言可以由语言自己定义"。zio 换掉了表示层(正规表、不可变结构),但定义语言的那一页代码——`eval`/`apply`——原样成立。
