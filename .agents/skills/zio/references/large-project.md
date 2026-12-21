# 大项目四步工作流与诊断速查

## 四步渐进工作流

### 第 1 步 定界（Scope）

- 确认**输入设计**：相关 ADR（`docs/design/adrs.org`）与 spec 条款已读；决策状态 ≠ 实现状态，`docs/plan/` 只告诉你实现到哪。
- 确认**真实依赖**：模块头 `(require …)` 的显式依赖、`package.zio` / `zio.lock`、宿主 profile 能力（`14-profiles.org`）。
- 写下**行为验收**（stdout / 错误类别 / 诊断码）与**不做事项**。
- 没有设计结论的语义问题先作决定（ADR 提案），不让代码偶然定案。

### 第 2 步 切片与合同（Slice & contract）

- 选最小切片：一个模块或一个泛型函数族；跨切片的真实依赖串行，独立切片并行；避免多个任务同时改同一个核心文件。
- 先定**模块头与导出面**：`(module a/b (edition 1) (typecheck …) (require […]) (export […]))`，默认私有，`:refer` 显式。
- 先写合同：`zio/test` 的 `deftest` + 类型化错误断言 + `expect` 快照；conformance 用例放 `tests/conformance/<章>/`；错误类用例断言 stderr 文案或 `--json` 的 `code`。
- 边界改动（FFI / 宿主 / 能力 / MOP）先对照 `boundaries.md` 四红线。

### 第 3 步 实现与定向验证（Implement & verify narrowly）

- 按 `patterns.md` 唯一主写法写；函数值 `#'f`，值槽函数 `(call f …)`；参数表圆括号。
- `zio check --json <file>` → 按 `errors.md` 修 `diagnostics[].code`；再 `zio test <file> --filter … --json`。
- 效应/续体/Extent 改动跑 `just test-contract` 等定向合同；性能结论只用 `--profile release` 的 micro-benchmark，迭代期不跑全量。
- 报错先查 `errors.md` 的真实文案映射，不要凭猜测改代码。

### 第 4 步 收口（Close）

- 快速门 `just check`（fmt + lint + 快速单测，目标 < 2 min）；影响面大再 `just test` / `just verify <profile>`。
- 语法示例逐块用 fresh CLI 实跑 stdout / 错误；站点改动构建后真实浏览器核对。
- 文档归位：语义变更 → ADR/spec；用法 → `docs/book/`；实现证据 → `docs/plan/`（区分源码存在 / 合同 / 当轮实跑 / 发行验证）。机器统计只由 `tools/project-status.sh` 生成。
- 报告只写实际运行的命令与结果；旧数字、源码推断、设计目标分别标明；paca 不可用时在 `docs/plan/` 明确记录未同步。
- 提交前 `detect_changes`（codebase-memory 可用时）并核对 root_path 是当前 checkout；不覆盖用户无关修改，不擅自提交或推送。

## 诊断码速查（E001..E109，详见 errors.md）

| 码 | 一句话 | 第一步动作 |
|---|---|---|
| E001 | 符号 / 函数 / 泛型函数未找到 | 定义或 `:refer` 导入；头位未命中看是否值槽函数 → `call` |
| E002 | 函数当值用 / 值槽名当头位 / 特殊形式取值 | `#'name` / `(call f …)` / `(help 'x)` |
| E003 | 未初始化前向绑定 | `let*` 或调整顺序；互递归用 `labels` |
| E004 | 形式畸形 / Reader 拒绝 | 对照冻结写法；检查 `#` dispatch、map 奇数、点对、嵌套 ≤4096 |
| E005 | 宏展开错误 | 定位调用点 span 与展开链；`gensym` |
| E006 | 类型错误 / 非函数 / 非泛型函数 | 修实参类型；`defgeneric` 先行 |
| E007 | 参数数量不符 | 修 arity；多 arity 用多分支 |
| E008 | 越界 / 除零 | 守卫索引与分母 |
| E009 | `recur` 非尾位 / 无 `loop` | 移到 `loop` 尾位 |
| E010 | 效应 / 续体 / Extent 违例 | 加子句或 `&else`；续体不跨 run/Fiber/barrier；清理内不 perform |
| E011 | 能力拒绝 / 只读路径 / 配额 | `--grant` / `--grant-net`；`require` 不授权 |
| E012 | 装载 / 编码错误 | 检查模块头、路径、编码 |
| E013 | 取消 / 超时 / 死锁 | 加预算；Future 不在同 Fiber deref |
| E014 | 未捕获条件 / 断言失败 / `no-matching-arity` | 加 catch 类别或类子句；补分支 |
| E015 | CFFI 边界错误 | 只用 Tier1 允许集；显式释放 |
| E101 | `invalid-handle-clause` | 修子句形制 |
| E102 | `duplicate-effect-clause` | 元子句各至多一次，操作不重复 |
| E103 | `invalid-handle-option` | 参数表 `()`/`[]`；Extent 合法格 |
| E104 | `unsupported-handle-option` | 去掉未知选项 |
| E105 | `invalid-effect-parameters` | 参数表不传 `nil` |
| E106 | `invalid-declare-clause` | `declare` 放块首 |
| E107 | `declare-conflict` | 合并同名声明 |
| E108 | `open-effect-call` | 声明被调方闭合 `:effects` 或 `handle` 包住 |
| E109 | `undeclared-export` | 导出前 `(declare #'fn (Fn …))` |
| E999 | 未细分 | 记录复现；新增稳定错误类须分配独立码 |

## 大项目结构约定

- 包清单 `package.zio` 纯数据：身份、`(edition N)`、直接依赖、公开模块、target / IOProfile、外语依赖；Workspace 显式列成员、共享 `zio.lock`；测试/构建依赖不泄漏到运行闭包。
- 模块身份 = `(包名, 主版本, sha256, 模块路径)`；每包每主版本至多一份；离线构建不联网。
- 路径：包 `zio/rill`、模块 `zio/rill/cli`、成员 `cli/run`；同包 `./util` `../common`；包根 `self/config`。项目模块与保留根（`io`/`fs`/`net`/`test`）同名时走 `self/`。
- 每个模块自带 `(typecheck …)`：常规模块 `:off` 零打扰；写了 `declare` / `the` / `:type` / 闭合 `:effects` 的模块在 `zio test` / `zio check` 默认 `:warn`。
- 热重载边界：开发重载仅在新版本校验成功后替换注册；已捕获的函数引用保留旧定义身份；模块不捕获 REPL 私有绑定。
- 跨 Edition：不同 Edition 包可共存；宏按定义处 Edition 展开；值跨边界要求相等与哈希合同一致否则拒绝。
