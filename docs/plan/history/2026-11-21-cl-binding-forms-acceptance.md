# CL 绑定形状与并行语义验收记录（ADR-051／052，语言战役第一片之一）

- 日期：2026-11-21
- 源码修订：feat/cl-binding-forms @ 3876b5b（基线 dev＝docs PR #65 合并点 da54a85）
- 工作区限定：zio 主仓独立分支工作树；apps/server/selfcheck.mjs 与 tools/build-site-zioge.sh 的 P7-c 未提交改动全程未混入
- OS／CPU：macOS 26.6.2／Apple Silicon（arm64）
- 构建模式：debug（cargo test 门）；wasm 为 release（tools/build-wasm.sh）
- 运行 profile：脚本／REPL／VM 默认面；未加载 std.cl 的合同矩阵
- 取舍来源：2026-11-21 用户四项裁决（分组括号为主、let 真并行、`,`/`,@` 唯一 unquote 且 ~ 退役、语法形状 CL 化而数据字面量保留）

## 命令与实际结果

| 门 | 命令 | 结果 |
| --- | --- | --- |
| 绑定合同（8×3 面） | `cargo test -p zio-core --test bindings_semantics_contract` | 8 passed / 0 failed |
| 解构／形参面 | `--test destructuring_contract --test lambda_list_contract --test multi_arity_contract` | 20+12+14 全过 |
| Lisp-2／CL native | `--test lisp2_contract --test cl_native_contract` | 17+19 全过 |
| 调度／工具链 | `--test scheduler_contract --test toolchain_contract` | 12+30 全过 |
| 元循环 | `--test meta_interpreter_contract` | 18 passed（两例按 ADR-051 迁 let*） |
| 读取面（Slice B） | `--test reader_dispatch_contract --test lexer_literal_contract --test syntax_atom_contract --test runtime_contract` | 10+12+2+24 全过 |
| fmt | `cargo test -p zio-cli --test fmt_contract` | 5 passed |
| 全仓强制门 | `cargo test -p zio-cli --test let_lint` | 1 passed（全仓 .zio 扫描 + fn 体下潜） |
| 终门 | `cargo test --workspace --all-features --exclude zio-lang --no-fail-fast` | 旧门 784/0（48 套件）**含陈旧二进制假绿**（见下）；全新重跑：1133 passed / 1 failed（87 套件次，含 self_hosting 4/4）——唯一失败为 letfn 裂缝（见下），修复后 stdlib_surface 43/43、toolchain 30/30、runtime 24/24、example 2/2、let_lint 全过，全绿 |
| self-build | `cargo test -p zio-core --test self_hosting`（单线程，3 小时预算） | ✅ 4 passed / 0 failed（2026-11-21 终验 4298.82s ≈ 71.6 分钟；main 基线同场景同量级——debug 自举编译固有极慢，非回归） |

## 最小复现（正常路径 + 边界路径）

正常路径（分组括号、并行、逗号 unquote）：

```lisp
(def x 99)
(let ((x 1) (y x)) y)          ; => 99（并行：y 的 init 看外层）
(let* ((x 1) (y x)) y)         ; => 1（let* 顺序）
(let (([a b] [1 2])) (+ a b))  ; => 3（分组 + 解构）
`(a ,@(list 1 2) c)            ; => (a 1 2 c)（,@ 拼接）
```

边界路径（类型化拒绝）：

```lisp
(let ((x 1) (y never-bound)) y)  ; symbol not found: never-bound（并行语义）
(let [5 x] x)                    ; binding name must be a symbol（表单错误先于求值）
(let ((x 1) (y)) y)              ; grouped binding pair must be (name init)
(unquote 1)                      ; unquote (, / ,@) used outside quasiquote（运行面）
,x                               ; 类型化拒绝（逗号是 token 边界，不再静默进符号）
~x                               ; 读作符号 ~x（~ 退役为普通符号字符）
```

三面一致性：以上正反例由 bindings_semantics_contract 在 AST／meta／编译 VM 三面同时对拍；wasm 引擎 node 探针四项（分组+并行 99、`,(unquote)`/`,@` 正确、let* 顺序 1、兄弟引用拒绝）复验浏览器路径。

## 测量边界与挂账

- 全仓 .zio 迁移 133 处＋生成点 6 处＋内联测试源 15 处＋meta 合同 2 例＋文档 21 处（~ 拼写：.zio 27 处、.rs 50 处、org 21 处）。Rust 测试裸字符串与 org 文档块不在 let_lint 静态门内（合同覆盖）；~ 拼写迁移曾漏 examples 4 文件——终态复扫为强制步骤（已在第二轮归零并实跑验证）。
- 自举性能基线：main @ 8efac0e `zio compile compiler.zio`（debug）4:38.60；本分支 5:02.04（+9%，来自每 let 一次 canonical 检查）。self_hosting 三阶段测试慢（>15 分钟）——合同门的超时预算必须按此量级设置。
- 预存问题（本轮记录，已开 issue）：`symbol not found` 逃逸 `try (catch any …)`——main @ 8efac0e 与本分支同现，与 language-reference「any 匹配全部、错误类别含未绑定符号」矛盾。（2026-11-21 自描述章验收实测修正口径：运行期形状全部可捕获；逃逸仅限**编译期**错误——宏展开/模块编译，use-zio/zio#67）
- lint 静态门不含 Rust 测试裸字符串与 org 块（内联源），由合同测试与 example 实跑覆盖。
- **letfn 互递归裂缝（2026-11-21 全新门现形）**：let 并行化暴露 stdlib `letfn` 的语义空洞——展开成 let 后 fn 体捕获外层环境，兄弟互调（CL letfn 的本义）报 `symbol not found: f`（stdlib_surface `letfn_binds_fn_values_like_let`，全新门 1133/1 唯一失败）。修复为 CL 语义：宏展开改「单层并行 let 建 nil 槽 + set! 依序赋值 fn」，fn 体捕获该层槽位 → 互递归成立（CLI/wasm 双面实测 `(letfn [(f [x] (* x 3)) (g [y] (f y))] (g 2))` = 6）。同族宏排查：case/as->/cond->/dotimes/when-let 均单绑定，无同类问题。文档注释同步改写（旧口径「no mutual reference promised」是顺序 let 时代单层可变 env 的事后描述，非设计意图）。
- wasm 引擎随 std 修复再重建（tools/build-wasm.sh），node 探针五项：letfn 互递归 6、分组并行 99、let* 顺序 1、逗号 unquote、向量字面量——全过（fed Buffer 探针法）。
- **陈旧二进制事故（2026-11-21 自描述章验收时发现）**：上轮 784/0 门里 `toolchain_contract::procedural_macros_expand_once` 吃了迁移前编译的陈旧测试二进制而假绿——该测试内联源仍用 `~expr`（ADR-052 退役拼写），全新重编译即现 `SymbolNotFound("~expr")`。已修（`,expr`，30/30 复跑过）并触发**全新完整门重跑**（本轮终验即全新构建）。教训：迁移类批量改写后，合同门必须确认测试二进制对被改源文件是新鲜的；`cargo test` 增量编译在测试文件被改时才会重建对应套件，改 .rs 内联源恰好走这条路径。
