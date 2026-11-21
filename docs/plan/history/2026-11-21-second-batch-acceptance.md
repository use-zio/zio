# 第二批验收记录：宏与模块／值与集合／标准库／数值模型（语言战役第二片）

- 日期：2026-11-21
- 章节：逐章计划第二批四行（宏与模块、值与集合、标准库、数值模型）；四章共用一组键与集合数据（计划第二批约定），本记录按章分节
- 源码修订：main @ 5762c58 之上加 into/跨宽键修复（本记录提交时的分支头）
- 工作区限定：zio 主仓独立分支工作树；apps/server/selfcheck.mjs 与 tools/build-site-zioge.sh 的 P7-c 未提交改动全程未混入
- OS／CPU：macOS 26.6.2／Apple Silicon（arm64）
- 构建模式：debug（CLI 实跑＋合同测试）；**性能断言未做**（逐章计划要求性能比较单独用 release 构建，本记录只记语义与边界）
- 运行 profile：脚本面（`zio -` stdin）、VM 权威面（合同内嵌 bytecode::run_source）
- 依赖规则：ADR-021（VM 权威面）、ADR-028 细则（任意精度整数与跨宽 `=`）、ADR-036（多集合游走）、ADR-047（文档模型）

## 一、标准库章——into 对照矩阵（含 #58 处置）

**修复**：into 的 list 目标分支重写（原递归以 `nil?` 为终止——向量 rest 永非 nil（#58 无限递归）、空表又非 nil（空表也炸），注释与代码不一致）。新语义：**列表目标按 CL `append` 把来源元素按序接到尾部**；向量目标逐个 conj（原样保持）；空来源（nil／空表／空向量）返回目标不变；非序列来源／目标类型化拒绝。

**取舍依据**（language-standard.org:133 把「列表目标的元素顺序」列为待定议题，本修复为其落地提案，PR 内供审核）：
1. 原实现的注释字面意图「appended in order」（头插逆序与此矛盾）
2. 与向量目标对称（`into [] (list 1 2)` = `[1 2]` ⇔ `into (list) [1 2]` = `(1 2)`）
3. CL `append` 传统（战役 CL 底色）；全仓用点全是向量目标，list 目标无迁移成本

**实测矩阵**（CLI 实跑，合同 collection_keys_contract 对拍）：

| 案例 | 结果 |
| --- | --- |
| `(into [] (list 1 2))` ／ `(into [] [1 2])` | `[1 2]` ✓ |
| `(into [0] (list 1))` ／ `(into [0] [1])` | `[0 1]` ✓ |
| `(into (list) [1 2])` | `(1 2)` ✓（**#58 修复**） |
| `(into (list 0) (list 1 2))` ／ `(into (list 0) [1 2])` | `(0 1 2)` ✓ |
| `(into [] (list))` ／ `(into [] [])` ／ `(into [0 1] [])` | `[]` ／ `[]` ／ `[0 1]` ✓ |
| `(into (list) (list))` ／ `(into (list 0) (list))` ／ `(into (list 0) nil)` | `()` ／ `(0)` ／ `(0)` ✓ |
| `(into "x" [1])` ／ `(into [] "xy")` ／ `(into (list) "xy")` | 类型化拒绝 ✓ |

受影响套件复跑：stdlib_surface 43/43、runtime 24/24、example 2/2、let_lint 全过。**#58 以本修复关闭**（提交信息带 Closes）。

## 二、数值模型章——跨宽整数 map 键裂缝修复

**裂缝精确形状**（实测复现）：谓词面 `=`／`<` 已跨宽（`=` 按数值精确计算，ADR-028 细则承诺 ✓）；但 `Value::PartialEq`（喂 `equal?`、map 键）与 `Value::Hash` 无 `Integer↔BigInt` 跨变体分支——`(equal? 5 <bigint-5>)` = false、`(get {5 "m"} <bigint-5>)` 报 key not found。裂缝真实存在：算术不归一——`(- 2^64 2^64-5)` 产生 BigInt 表示的 5（`bigint?` 为真），谓词面过、键面 miss。

**修复**（value.rs，规则明确——spec 已承诺，实现补齐）：
- `PartialEq` 加跨变体分支（`to_i64` 数值等值）
- `Hash` 把判别式并入各分支：BigInt 落在 i64 范围内时按 Integer 判别式＋i64 payload hash——同值同桶，跨变体 `PartialEq` 封口；超宽值按原 BigInt hash，与机器整数天然异桶

**实测**（合同 collection_keys_contract）：双向命中、`assoc` 合并两表示为一槽、`keys` 去重 count=1、算术 BigInt 命中宽键、`contains?` 正确区分、`equal?` 与 `=` 一致。受影响套件：numeric_boundary 20/20、reader_dispatch 12/12、multiple_values 10/10 无回归。

**边界口径**（既有 numeric_boundary_contract 已覆盖，本记录引用）：i64 溢出类型化拒绝、超宽字面量逐位精确、JSON 对超宽整数拒绝并提示字符串交换、wire/image 往返保持 i64 与 float 位型。性能比较未做（release 单独口径，见逐章计划）。

## 三、值与集合章——持久共享与可变单元（与二章共用数据）

合同实测（与数值章共用键集）：
- `assoc`／`vector-conj` 构建新结构，原 map／vector 形状不变（`(get base wide)` 在扩展后仍可达）
- **可变单元**：promise 放进持久 map——交付前 `deref` 是类型化拒绝（"promise not delivered"，`try/catch any` 可捕——运行期形状又一证）；交付后经**原 map** 读取即见 99——变化的是单元，不是集合
- 跨宽键命中即值章「同值不同表示的键交叉查询」实测项

## 四、宏与模块章——展开后名字归谁

合同 macro_hygiene_contract（5 测试，VM 权威面）＋ CLI 取证：

| 取证项 | 结果 |
| --- | --- |
| 同名临时变量 | 宏展开的 `(let [tmp …])` 是调用点的**新词法作用域**——遮蔽不冲突：`(twice-fixed (+ 1 2))` = 6 且调用点 `tmp` 保持 100 |
| 展开体读调用点 | 展开体裸名在调用点词法环境解析（`(+ tmp outer-seed)` 读到调用点 `outer-seed`） |
| 宏体裸名 | 按**定义环境**求值——宏体里为展开准备的每个名字必须引用（反引号＋逗号模板为日常写法，本合同全部用模板书写并过） |
| gensym | 完全避开遮蔽（`(twice-safe (* t 2))` = 28、t 保持 7） |
| 展开观测 | `macroexpand` 返回展开产物（`(+ 41 1)`）；双次求值陷阱实证（拼接两次输入 → `calls` = 2）——单次求值宏须先绑临时 |
| 错误来源 | 展开期错误（宏体 `symbol not found`）与展开后代码的运行错误（`division by zero`）**均指向调用点**（line 2 col 1）——第 7 章 debug 来源映射的宏章后果 |
| 宏跨模块 | 模块导出宏在导入点展开：`(require :mhelp)` 后 `(mhelp/double-m 21)` = 42，展开体 `*` 在导入点解析；模块内 `defun` 同验（42） |

## 合同与文档清单

- `collection_keys_contract`（6 测试）：三章共享键与集合数据——into 矩阵、跨宽键、持久共享与可变单元
- `macro_hygiene_contract`（5 测试）：宏章取证项
- into 的行为断言由 `collection_keys_contract` 承载（原实现零行为测试，stdlib_surface 不重复）
- language-reference 库入口段补 into 口径（向量 conj／列表 CL append／跨宽键一句）
- into 修复文件：langs/core/assets/std/core.zio（含三内部助手）；跨宽键修复文件：langs/core/src/value.rs

## 测量边界

- 全部语义断言在 debug 权威面（bytecode::run_source）；AST/meta 面共享同一运行时值层，未单独对拍（值层无面差——面差在 reader/expand/analyze，属读取与宏已验收范围）
- into 大规模性能未测（持久列表尾追加为 O(n·m)；stdlib 场景小集合，性能口径归 release 构建）
- 宏跨模块取证用文件模块加载约定（tempdir + require）；bundle/package 面的宏分发沿用既有 package_contract
- 可变单元取证用 promise/future 面；buffer 变异（buffer-set!）不进本记录（I/O 章范围）
