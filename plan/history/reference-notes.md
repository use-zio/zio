# 语言参考迁移：实现背景与历史验收

本文保存从语言手册正文分离的实现说明、程序限制和验收记录。以下“当前”“本轮”和日期均属于迁移前原文语境，不是本次文档重整执行了这些检查，也不是实现状态的新增判定。新的工作入口是[计划](../README.md)；完整原文另存[语言参考](design/language-reference.md)和[语法速查](design/syntax-reference.md)。

## 程序边界提醒

- 可复制数值示例只使用 i64 范围内整数。超 i64 的整数字面量可能回退为 f64 并静默舍入；不能用它验证精确大整数。checked 算术会拒绝整数溢出，不自动提升。
- `syntax-rules` 只具有部分卫生；现有对象形式不等于完整 MOP，槽 accessor 元数据不自动生成函数。
- future/promise/channel 的同步行为不是并发调度或线程安全保证；GC 和 Value 的线程可发送性是不同问题。
- 源码装载、显式整文件编译、元循环观察入口、产物与各宿主的证据要分别记录，不能把历史三执行面对照当成三个语义权威。

## 迁移前语言参考：装载、自举、制品与宿主说明

以下为原文第 1–122 行，完整保留其历史措辞。

# Zio 当前语言参考

更新：2026-11-04。范围：当前语言语义、VM 默认装载与自举合同，以及同步本地 condition/restart；镜像、应用导出与完整发行的实施状态以[特性矩阵](../feature-matrix.md)为准。先看[语言地图](design/language-map.md)了解完整目标与学习分支，写程序时可用[语法速查](../../book/syntax-reference.md)；两者均不把规划能力视为已实现。

本文是写当前 Zio 程序时的语义入口；历史教程与设计文档冲突时，先依据当前实现与行为合同核对，不能把历史目标当成已支持功能。语言由表达式、值、作用域和可观察行为定义，不由某个 Rust trait 或宿主内存布局定义。

## 状态与证据

- **现有公开语义**：下文描述当前 reader、VM 默认执行路径、标准库及宿主边界；例子中的“预期”是语义说明，未注明实跑的例子不代表本轮已执行。
- **当前执行合同**：ADR-021 后，`bytecode::run_source` 逐顶层 form 编译并执行 VM；脚本与 REPL 等生产装载入口使用此路径。`toolchain_contract.rs` 已收敛为 VM 合同，`vm_loader_contract.rs` 覆盖跨单元绑定与宏等行为。本文末尾三执行面的数字和命令是历史验收，不描述当前默认执行器。
- **Zio 元循环执行面**：`langs/core/assets/interpreter/` 中的 reader、evaluator、expand 用 Zio 实现；元循环保留显式教学／观察入口。Rust AST 提供 stage-0 引导，不再作为新语义的并列权威；Rust 仍提供值、环境、对象、宿主及指令执行机制。
- **目标与实现分开**：镜像、应用导出、WASI 和原生 JS 已有实验性实现及历史证据，不能整体归为未实现。通用引擎适配、Rust/Zig 等外语接入、inline／`#tag[=[...]=]` 外部源码块不是当前通用语法；设计见[语言工具链设计](specs/2026-10-11-zio-language-toolchain-design.md)、[实施计划](plans/2026-10-11-zio-language-toolchain.md)与[外部语言引擎适配](specs/2026-10-19-zio-foreign-engine-adapter.md)。逐项交付状态仍查特性矩阵。

实施及实跑状态以[特性矩阵](../feature-matrix.md)和实施计划的证据记录为准。本文不预填新合同通过，不作性能推断。

### 显式 Zio 元循环入口

```zio
(zio-meta-read "(+ 20 22)" "sample.zio") ; 返回 SyntaxNode 向量，不执行目标源码
(zio-meta-eval "(+ 20 22)" "sample.zio") ; 返回 42；当前环境中的定义会保留
```

Rust 嵌入端对应 `interpreter::read_source`／`interpreter::eval_source`。目标源码由 Zio reader 读取；普通函数、宏展开及模块初始化由 Zio evaluator 执行，不把目标表达式交回 Rust AST。原生函数按真实绑定身份识别；用户自定义一个名为 `eval` 的 native binding 不会被替换。模块授权、导出、加载失败清理与宿主 I/O 权限沿用当前 context，不因切换执行面增加权限。

控制状态和 continuation 显式保存；普通调用、tail/recur 及内置 map/filter/reduce/apply/sort/future-call 回调不以目标递归嵌套 Rust evaluator。外部嵌入者提供的同步 native callbacks 仍可能重入宿主调用栈；环境句柄记录随创建数量增长，不宣称常量空间或性能提升。future/chan 保持同步语义，syntax-rules 保持现有卫生子集。本入口不是镜像、应用导出或 Rust-free 发行包。

### 编译前端与自举命令

```sh
cargo run -p zio-cli -- self-build --verify
# 可选：--out-dir /tmp/zio-stages；默认 target/zio-self-build/
bash tools/smoke-self-build.sh
```

前端由 `langs/core/assets/interpreter/{reader,expand,evaluator}.zio` 与
`langs/core/assets/compiler/{analyze,compiler}.zio` 组成：读取目标源码、宏展开、词法绑定、
尾位置与 capture/global 选择由 Zio 表达。Rust 保留引导解析、值/环境/错误投影、
指令执行、wire 校验和 float bits，不把目标源码交回 Rust reader 或 expander。

Stage 0 是解释执行的 Zio 前端；Stage 1 编译整个前端，Stage 2/3 各在 fresh
context 安装上一代完整制品后再编译。旧前端绑定全部移除，不能借用缺失 helper。
`--verify` 读取写出的三个 JSON 文件，逐字节比较，并在 fresh context 验证
四个编译入口与 sum=10、closure=15。构建 context 使用空模块根，不借用外部模块。
这证明首轮便携字节码固定点，不代表 Rust-free、机器码 AOT、镜像或全套发行。

### 镜像与编译制品

```sh
zio image save PROGRAM.zio -o IMAGE [--root NAME]...  # 评估并保存静止镜像
zio image inspect IMAGE                              # 只读元数据，不恢复
zio image run IMAGE [--eval EXPR] [--grant-dir DIR]... # 空模块根恢复后执行
zio compile PROGRAM.zio -o OUT                        # 编译为便携模块
```

`save` 的 roots 默认是程序结果（名 `root-0`），`--root NAME` 保存指定绑定。
`run` 在空模块根的 fresh context 恢复，按名绑定 roots，再求值 `--eval`；
文件访问仅限 `--grant-dir` 授予的根目录，根外读取按拒绝处理——镜像本身不携带
任何权限或凭据。`inspect` 只做结构与预算校验，不触发恢复。

```sh
zio build examples/toolchain/app.zio --target native -o /tmp/zio-app
/tmp/zio-app
```

`build` 产出单文件应用：native 为 runtime 二进制 + JSON payload + 带校验和的
footer；`--target browser` 产出单个 HTML（glue URL + 内联 base64 payload）；
`--target wasm-wasi` 产出单个 `.wasm`（WASI runtime + 编译进模块的 payload）。
三者共用同一 payload 合同，由原生启动钩子或 `ZioSession.run_bundle` 执行。
输入支持源码（`.zio`）、便携模块（`.zioc`）与镜像（`.zio-image`，需
`--entry EXPRESSION`）。模块依赖在构建期按真实 reader 扫描声明闭包，缺失
即拒绝构建；未声明的 `require` 在运行时也无法触碰 checkout。WASI 应用的
宿主文件访问需要 preopen **且** `--grant DIR`；浏览器专有依赖（`js/*`）
在 WASI 构建期拒绝。


## 原生 JavaScript 互操作（J00）

`libs/interop/js.zio` 包装一个嵌入式 QuickJS 引擎（`js/new`、`js/eval`、
`js/call`、`js/invoke`、`js/get`、`js/set`、`js/on`）。跨语言边界是显式的：

- 整数在 JS 安全范围内精确；`2^53` 以上的 BigInt 精确过界为整数，绝不折叠；
  非有限数（NaN/±Infinity）按名拒绝。
- 字符串按值过界；对象与 Promise 是**不透明句柄**，带所属引擎 id，跨引擎
  使用按名拒绝；Promise 不隐式 await。
- 方法用 `js/invoke`（或包装的 `invoke`）带接收者调用，保持 `this`。
- 回调（`js/on`）同步；失败的宿主回调在 Zio 边界以名报错。
- 引擎默认没有 FS/network/process 权限；无限循环经 interrupt handler 中断、
  heap cap 经 memory limit 触发，均为具名错误且 context 事后可重用。

```sh
zio --lib-dir . examples/interop/js.zio
```

## 查询与帮助（ZIO-003/004）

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
源码注释沿用[既有约定](design/libdoc-convention.md)，alias 保留原 callable 的源码修订；
缺少 span 的生成代码、布尔/nil body 或旧制品不按同名文件猜文档。
查询只查根环境；不执行目标、getter/printer、宏或示例，不加载模块。

实现：`langs/core/src/builtins/query*.rs`；合同：`langs/core/tests/query_contract.rs`。
实际 CLI/REPL 示例：`cargo run -p zio-cli -- examples/toolchain/query.zio`。
完整结果结构与边界见[查询合同](design/ai-language-interaction.md#4-查询合同-v1zio-003)。


## 迁移前语言参考：实现限制原文摘录

当前整数 `+`、`-`、`*`、取负及 `i64::MIN / -1` 的溢出报错，不自动提升为大整数。排序 `<`、`<=`、`>`、`>=` 是数值排序，整数比较保持精度，整数／浮点混合比较不先把大整数无条件转成浮点；非有限浮点排序及字符串排序拒绝。混合浮点算术仍可能损失整数精度。当前 reader 对超出 i64 的整数字面量会尝试 f64，可能静默舍入；不得依赖此路径进行精确大数计算。BigInt／Ratio 数值塔属于重设计目标，不是当前能力。`sqrt` 接受一个非负有限标量数值并返回浮点，不是张量操作。

`(def name expr)` 先求值 expr，再建立／替换**当前作用域**绑定并返回值；顶层 def 保留于当前会话，局部 def 不等于强制写入全局。`defn` 是当前作用域中命名函数定义。`(set! name expr)` 更新最近的已有绑定；若整条环境链没有该名称，则在当前作用域创建绑定，返回新值。闭包读写所捕获绑定的行为属于 AST／VM 对照合同，不能以两个实现使用不同存储机制解释差异。

当前 `loop` initializer 在**外层环境**求值，不能将 let 的顺序绑定规则直接套给它；body 要求单个表达式，多表达式使用 `do`。`recur` 必须位于 loop 的尾位置，参数个数等于 loop 绑定数；参数按旧一轮绑定从左到右求值，再一起替换下一轮值。不承诺函数级 recur。日常源码入口已走逐 form compile→VM；显式整文件编译仍需独立核对阶段合同。

执行阶段有区别：默认源码装载逐顶层 form 编译并立即执行 VM，前一 form 安装的宏可供后一 form 使用；显式 `compile_source` 整文件在编译阶段展开，`execute_module` 才运行普通表达式。宏的展开期 I/O 不属于运行期 I/O，不能要求两种装载方式有相同的跨阶段输出顺序；整文件编译所需 helper 必须已在编译环境中可用，不能依赖尚未执行的普通顶层定义。AST 的求值时展开仅作为引导／历史对照说明，不定义当前默认阶段。外部语言 `inline` 的阶段合同仍属于后续 E00。

现阶段显式编译拒绝依赖运行时局部捕获的宏声明；不能把 AST 可以捕获局部环境的过程宏，直接推断为编译期能够取得相同的运行时绑定。这个限制必须显式报错，不能用 `nil` 代替捕获值。

当前子集包含按顺序匹配的 pattern／template 子句、`_` 通配、符号／字面值、列表及定长向量模式、列表尾部 `...` 重复和对应模板替换。模板引入的 let／let*／loop 绑定、fn 参数及定义名称会与其引用一起改名。自由引用保持名称，仍在调用者环境解析；这不是完整 definition-site 标识符绑定模型。literal 匹配不是完整作用域感知标识符等价，不承诺任意嵌套 ellipsis、向量重复或完整 Scheme 卫生性。新宏应以已有子集的运行合同为边界。

类支持单个父类或父类列表及当前 C3 线性化；槽定义是列表，记录 `:initarg`／`:accessor` 元数据，**当前不自动安装 accessor 函数**。实例构造当前按传入的关键字直接存槽，例子用同名 `:value`，不能据此宣称任意 initarg 到槽名的映射已实现。槽读取使用 `slot-value`。方法参数可为无约束符号或 `(name ClassName)`；支持 primary、`:before`、`:after`、`:around` 方法组合及方法中的 `call-next-method`。多语句方法 body 请用单个 `do`，不要假定它与 fn 的多 body 糖完全一致。类解析、继承槽、组合顺序与 next-method 都应依已有对象合同核对，不将规划的 eql／predicate specializer、完整 condition／restart、完整元对象协议写成已支持。`defpackage` 当前记录 package／use／export 信息，不替代 module 的加载和授权机制。

try 顺序执行 body；成功返回最后结果，失败转入匹配的尾部 catch。catch type 可为符号／关键字；类别包括 `symbol-not-found`、`type-error`、`wrong-arg-count`、`division-by-zero`、通用 `error`，`any` 匹配全部。handler 有局部 `*error*` 字符串，不是结构化异常对象；无匹配则传播原错误。当前 AST 从末尾收集 catch，因而多个匹配 catch 由**源码最后的匹配子句优先**；不要误以为按源码首个匹配。try body 当前不承接外层尾位置，匹配 handler 的最后表达式可承接。

**当前没有 finally 特殊子句。** `(finally ...)` 被当作普通表达式，通常报未绑定符号；它不保证清理资源。L00 合同必须记录此拒绝边界，不把设计中的 finally 目标当作能力；后续增加需要同时定义正常／异常／handler 失败下的次序与错误覆盖规则。

当前源码的 AST、Zio 元循环与显式编译／VM 均支持以下本地同步形式：

显式编译制品经 JSON round-trip 与 `.zioc` 原生应用已有历史运行验证；当前直接装载 `.zio` 源码也走 compile→VM，但不能据此推导所有产物和宿主均已重新验收。以上不包含预算／取消 condition 的恢复政策、活动执行栈保存或远程 restart，也不表示已发布的 WASM 已随源码升级。完整合同见 [condition/restart](specs/2026-10-16-zio-condition-restart-contract.md)，当前行为覆盖见 [`vm_condition_contract.rs`](../../langs/core/tests/vm_condition_contract.rs)。

`future-call` **立即同步执行**零参数函数并包装结果，错误在调用点传播；无后台线程。promise 经 deliver 后可 deref，未交付的 promise 当前快速报错而非等待。channel 是同步宿主消息队列；空队列 recv 与满的有界队列 send 可以阻塞当前执行线程。不能以存在 future／chan 名称推断并发调度、取消、安全隔离或不会阻塞。

browser WASM 会话保留自己的语言环境；输出走浏览器 console，不是原生 stdout。它没有 stdin／工作目录／文件写入能力，文件读取限已注册虚拟源码；当前 `read-line` 将缺少 stdin 的失败变为 `nil`。浏览器提供 `js/` bridge、对象句柄及解释器 dotted resolver；原生 CLI 不因此获得 JS 支持，编译路径与浏览器解释路径也不能无证据视为一致。DOM、fetch、计时器等能力属于浏览器宿主，不属于 Zio 核心求值规则。

## 迁移前语言参考：三执行面与 L00–L02 历史验收

## 名义语义类别与可运行合同

下表是 L00 历史三执行面对照类别索引，不是当前测试数量或默认执行合同清单。当前 `toolchain_contract.rs` 已收敛为 VM 单面；引导与自举另由 `self_hosting.rs` 验证。

| 类别／测试名 | 对应公开合同 |
| --- | --- |
| `lexical_bindings_and_captured_mutation` | let／let* 顺序、遮蔽、set!、捕获变异 |
| `call_arguments_are_left_to_right` | 实参次序及记录输出 |
| `truthiness_and_short_circuit` | nil／false、and／or |
| `rest_higher_order_and_closures` | rest 列表、闭包、HOF |
| `loop_recur_and_tail_calls` | loop initializer、recur、尾调用 |
| `quote_and_nested_quasiquote` | 引用、嵌套深度及列表／向量／映射模板 |
| `procedural_macros_expand_once` | 原始宏参数、单次展开与运行期副作用 |
| `syntax_rules_supported_subset` | literal、尾部 ellipsis 与模板替换 |
| `try_catch_and_finally` | catch、handler、finally 未支持边界 |
| `modules_export_qualified_refer_and_isolation` | 导出隔离、qualified／refer、加载缓存 |
| `zos_dispatch_and_next_method` | 对象、分派、next-method 子集 |
| `integer_precision_and_division` | 整数／浮点类别、精确比较与截断除法 |
| `runtime_errors_preserve_payload_and_location` | 求值错误类别、载荷、来源及输出 |
| `reader_errors_preserve_category_and_location` | 读取失败与来源 |
| `conditional_and_local_definition_results` | cond 列表子句、无命中、局部 def 与遮蔽 |
| `inline_module_and_alias_maps_preserve_exports` | 内联 Zio module、as 映射与作用域隔离；不是外语 inline |
| `errors_inside_functions_keep_definition_locations` | 函数 body 的错误来源不能变成 caller 来源 |
| `nested_handlers_preserve_outer_error_binding` | handler 错误传播、catch 优先级与 *error* 作用域 |
| `macro_effects_obey_entry_phase` | AST 即时展开与显式编译期／运行期的输出边界 |
| `mutual_tail_calls_and_variadic_rebinding` | 跨函数尾调用及 variadic frame 重绑定 |
| `local_definitions_shadow_outer_bindings` | 局部 def／defn 不修改外层绑定；定义执行前仍可查找外层值 |
| `local_forward_definitions_share_bindings` | 同一作用域的前向定义、相互尾递归，以及匹配深度 unquote 内定义 |
| `forward_bindings_remain_unbound_until_definition` | 预留绑定不等于已定义；无外层值时保留未绑定符号错误 |
| `compiled_errors_keep_the_source_revision` | 同名源码更新与产物迁移不能改变原错误来源 |
| `legacy_artifact_does_not_guess_error_source` | 无来源元数据的旧产物不借用当前同名文件的位置 |
| `compiled_macro_errors_keep_definition_source` | 编译宏的 body 错误保留定义版本，而非调用版本 |
| `vm_non_tail_calls_return_and_unwind_without_rust_recursion` | VM 1000 层普通调用返回，以及错误跨调用帧回到 catch |
| `equal_datum_syntax_keys_compile_deterministically` | 同 datum、不同源码位置的 map 语法键：跨 fresh context 产物字节一致，编译执行结果一致 |

历史三面验收分别建立 fresh context，比较值、结构化错误、来源与输出，不能复用先前定义或模块缓存。当前生产 `bytecode::run_source` 已逐 form compile→VM，不再经 AST 转发；显式整文件编译仍使用 `compile_source`／`execute_module`。元循环保留自身合同而非并列语义权威，以下 L00–L02 记录仅证明相应历史版本的验收。

L00 历史验收执行 `cargo test -p zio-core -p zio-cli`：238 项通过，包括当时的 28 项 toolchain、24 项 runtime、3 项 staged compiler 合同。Stage 1／2 编译产物规范 JSON 字节一致；Stage 2 安装整个编译模块及其辅助函数，不只替换入口。此固定点仍依赖 Rust reader／宿主机制，**不是**整门语言自举。可运行基线为 `examples/toolchain/semantics.zio`；L00 原生源码与 fresh-context 便携 VM 产物都验证了同样的 16 行输出及 nil 返回。

L01 最终 `cargo test -p zio-core -p zio-cli --no-fail-fast`：**258 项通过，0 失败**，其中 toolchain 29 项、元循环 17 项、syntax atom 2 项。元循环深度合同覆盖 10000 次尾调用、1000 层普通返回／错误回退及递归 map／reduce、3000 次尾部 apply；函数、回调、宏、ZOS 方法、模块初始化有禁止目标 Stage 0 AST 回退的运行检查。完整证据与保留边界见主计划 L01。

L01 WASM 已从当前核心重建，并在 Node 中调用实际 `ZioSession`：元循环执行同一基线返回 nil、console 精确记录 16 项输出；1000 层递归 map 返回 1000；包声明 `::use`／`::export` 与 AST 得到相同的 `[:core :answer]`；文件写入因浏览器宿主无权限被拒绝。原生 `meta-eval.zio` 示例也实跑输出相同 16 行。这是实际引擎验收，不是浏览器 DOM／视觉验收。

L02 实跑 `cargo test -p zio-core -p zio-cli --no-fail-fast`：**259 项通过，0 失败**。
CLI smoke 写出的 Stage 1/2/3 均为 739890 字节，文件 `cmp` 一致；
fresh 编译前端得到 sum=10、closure=15。合同覆盖 UTF-8 原始源码位置、
宏错误定义来源、坏版本/指令/常量拒绝、缺失 helper 禁止 Stage0 回退及保护回调身份。
重建 WASM 后，Node 实际 `ZioSession` 的 Zio reader/compiler 安装并执行编译宏，
得到同样的 sum/closure；元循环 1000 次尾调用返回 1000。Astro 构建 88 页，
HTTP 核对当前文档/状态和 WASM 字节，浏览器 DOM/截图核对自举命令段落渲染；
该文档视觉检查不冒充浏览器完整编译器自举或应用导出验收。

## 八例语法记录：迁移前验收声明

以下声明来自旧页，本次只迁移并保留八组程序与预期输出，没有重新运行。

**验证：2026-11-04，当前源码 debug CLI 的八个独立 stdin 会话全部运行成功，stdout 与本页逐字一致，stderr 为空。** 每个 `zio` 代码块均为独立程序，不依赖上一块、外部文件、额外授权或原生扩展；可逐块送入仓库根目录的 `cargo run -q -p zio-cli -- -`，已有 CLI 则使用 `zio -`。每块末尾是 `println`，返回 `nil`，避免 CLI 额外打印最终值。紧随其后的 `text` 块是此次核对的预期 stdout；该验证不是跨平台或性能验收。

## 12. 源码依据与验证记录

本页按既有语言参考组织，并核对了当前 [`vm/loader.rs`](../../langs/core/src/vm/loader.rs)、[`reader/reader.rs`](../../langs/core/src/reader/reader.rs)、[`builtins/numeric.rs`](../../langs/core/src/builtins/numeric.rs)、[`special/zos_forms.rs`](../../langs/core/src/special/zos_forms.rs) 和 [`CLI stdin 入口`](../../langs/cli/src/main.rs)。相关现有合同行为可继续查 [`toolchain_contract.rs`](../../langs/core/tests/toolchain_contract.rs)、[`vm_loader_contract.rs`](../../langs/core/tests/vm_loader_contract.rs) 与 [`vm_condition_contract.rs`](../../langs/core/tests/vm_condition_contract.rs)。引用测试文件表示证据位置，**不是声称本轮已运行这些测试**。

本轮先运行 `cargo build -p zio-cli`，再抽取本页全部八个 `zio` 块，在八个 fresh `target/debug/zio-cli -` 会话中分别运行：退出码均为 0，stdout 与相邻预期块逐字一致，stderr 均为空。构建保留 CLI 的两项既有 unused 警告，未改代码。本轮未运行完整合同测试、浏览器、WASI、发行安装或跨语言 benchmark；当前 VM 实跑不替代这些验收。
