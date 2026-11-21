# 字节码 VM 章验收记录（语言战役第一片之二）

- 日期：2026-11-21
- 章节：language-design-review.org 第 7 章「一次加法经过哪些帧？」（逐章计划「字节码 VM」行）
- 源码修订：feat/cl-binding-forms @ 95716de（ADR-051/052 与绑定验收记录之上）
- 工作区限定：zio 主仓独立分支工作树；apps/server/selfcheck.mjs 与 tools/build-site-zioge.sh 的 P7-c 未提交改动全程未混入
- OS／CPU：macOS 26.6.2／Apple Silicon（arm64）
- 构建模式：debug（CLI 与合同测试）；未做性能断言（逐章计划要求性能比较单独用 release，本章不涉及）
- 运行 profile：脚本面（`zio script.zio`／`zio -` stdin）、REPL 面（`zio` 无参）、wire 面（`zio compile`）、事件口＋教学口（合同测试内嵌观测器）
- 依赖规则：ADR-021（VM 唯一权威面）、ADR-039（调用点全局槽）、ADR-044（Lisp-2）、ADR-050（多值交付，第 7 章已有摘录）

## 命令与实际结果

| 观测 | 命令／载体 | 实际结果 |
| --- | --- | --- |
| 尾递归 wire | `zio compile sum-tail.zio -o tail.wire`（exit 0，1295 字节） | `sum` 体：`(sum (- n 1) (+ acc n))` 编译为 `tail-call 2`（L4C7），后随 `return`——帧原地转移 |
| 普通递归 wire | `zio compile sum-plain.zio -o plain.wire`（exit 0，1219 字节） | 递归调用 `sum` 为 `call 1`（L4C12，帧逐层生长）；外层 `+` 仍为 `tail-call 2`（L4C7）——尾位置跟消费走，不跟递归走 |
| 来源映射 | wire `debug` 数组 | 每条指令带行列（如 `tail-call` 对 L4C7＝第 4 行 `(sum …)` 调用点），与源码逐条对齐 |
| 捕获记录 | `zio compile adder.zio -o adder.wire`（exit 0） | `make-adder` 体恰为 `[closure 1, return]`；内层函数记录 `captures=[["local",0]]`，体含 `capture 0` + `tail-call 2`；`(add5 37)` 实跑 = 42 |
| 两变体实跑 | `zio sum-tail.zio`／`zio sum-plain.zio` | 均 = 500500（n=1000） |
| 脚本 vs REPL | `zio -`（stdin 整程序，打印末值） vs `zio` 无参（逐行 REPL） | stdin 面 `(sum 10 0)` 末值 55；REPL 面 defn → `#<function (n acc)>`、`(sum 1000 0)` → 500500、`(sum 10 0)` → 55——同一份定义两面同值，REPL 内 def 跨输入持久（ADR-021 同链） |
| 已有观测接口（事件口） | `cargo test -p zio-core --test observer_contract` | 10 passed（G01：trace 关于执行而非文本、off 即真 off、文本不是证据；分支/错误/宏展开带来源） |
| 教学口帧深（新合同） | `cargo test -p zio-core --test vm_frames_contract` | 终门复跑（见下） |
| 已有尾调用行为 | `--test toolchain_contract`（`loop_recur_and_tail_calls`、`mutual_tail_calls_and_variadic_rebinding`） | 30 passed（sum-tail 1000、互尾 1000：帧不增长的行为面既有证据） |

## vm_frames_contract（本章新增合同，5 测试，2026-11-21 终门实测）

`cargo test -p zio-core --test vm_frames_contract` → **5 passed / 0 failed**：

| 测试 | 断言核心 | 结果 |
| --- | --- | --- |
| `the_wire_shows_tail_versus_non_tail_recursion` | 尾变体恰 1 个 `[:tail-call 2]` 且无 `[:call 1]`；普通变体恰 1 个 `[:call 1]`＋外层 `[:tail-call 2]`；wire 经 `deserialize_module` 往返字节一致；两变体执行均 = 21 | ✅ |
| `the_teaching_port_shows_frame_depth_and_tail_flag` | 尾递归 n+1=7 次 `sum` 事件：首次非尾（深度 0）、其余全部 `tail=true` 且深度恒为 1（那一个转移帧）；递归事件来源恒 (4,7)；该帧恰好关闭 1 次、无更深返回 | ✅ |
| `the_teaching_port_shows_non_tail_depth_climb` | 普通递归 n+1=7 层：全为非尾调用、深度 0→6 逐层 +1、来源 (5,1)→(4,12)；基帧在攀顶深度 7 返回、入口帧在 0 返回 | ✅ |
| `script_and_repl_faces_agree_on_the_same_definitions` | 脚本面整程序与 REPL 面逐输入（共享 ambient ctx，repl:N 命名）同定义同值（500500／55） | ✅ |
| `the_wire_records_what_a_closure_captures` | 捕获闭包：maker 体 `[closure, return]`、内层恰 1 捕获槽、体读 `capture 0` 且 `(+ x n)` 为尾、执行 = 42 | ✅ |

**实测带来的两个真语义**（超出断言本身的发现）：

1. **调用事件深度＝压帧前帧数**（`state.calls.len()` pre-push/pre-transfer）：初次调用报告 0，尾转移各步恒报 1，普通递归逐层 0→6——帧深序列是教学口的直接产物，无需猜测。
2. **原生尾调用直通不发 Return 事件**：普通递归中间各帧由消费者 `+` 的 `[:tail-call 2]` 转移关闭，原生调用经 `Outcome::Return` 直接返回（engine.rs:1319-1321），不触发 `Instruction::Return` 的返回报告——只有基帧与入口帧各发一次返回。这正是 wire 面尾位置判定在运行期的可观测后果：中间帧不是被「逐层弹回」，而是被消费者的尾调用接走。

## 最小复现（正常路径 + 边界路径）

正常路径（尾位置判定 + 同链两面）：

```lisp
(defn sum [n acc] (if (= n 0) acc (sum (- n 1) (+ acc n))))   ; 递归调用＝尾 → [:tail-call 2]
(defn sum [n] (if (= n 0) 0 (+ n (sum (- n 1)))))             ; 递归调用喂给 + → [:call 1]，外层 + 仍 [:tail-call 2]
(defn make-adder [n] (fn [x] (+ x n)))                        ; captures=[[:local 0]]，体内 [:capture 0]
```

（`zio compile` 落 wire 后按指令号观察；实跑分别 500500／500500／42。）

边界路径（观测面性质，由合同测试对拍）：

- 教学口帧深：尾递归深度恒定、普通递归逐层 +1、返回反序闭合——「只有能拿到实际帧或事件时，才验收帧深」在本章成立（TeachingCall.depth ＝ 调用时活跃帧数，TeachingReturn.depth ＝ 帧关闭时计数）。
- 事件口 off 即真 off：无观测器时无 trace 容器、无序列化、同值同错（observer_contract 既有对拍）。
- wire 装载拒绝畸形输入：`malformed_portable_compiler_inputs_are_rejected`（self_hosting 套件既有对拍）。

## 测量边界

- 字节码/帧深结论均出自 debug 构建的权威面（compile_source→serialize_module 与 run_source），不含 release 差异；未测单步轨迹（VM 无单步接口，逐章计划的「只有能拿到实际帧或事件时才验收」适用）。
- REPL 取证用管道 stdin（逐行读）；交互 TTY 行为（行编辑、补全）不在本章范围。
- 教学口为宿主显式挂载的端口（core 永不自臂），CLI 未消费；其帧深/来源语义由 vm_frames_contract 直接对拍引擎发射点。
- 章节正文第 7 章同步补真实 wire 对照段与来源映射/捕获/教学口描述；教学指令示意与真实轨迹按正文约定各占其位。
