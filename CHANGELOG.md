# Changelog

本文件从 0.3.0 起维护；此前版本的历史见 `plan/release.md` 与 `plan/history/`。
语义变化以 docs/book 为准，本文件记录可观察差异与发布物。

## 0.3.0 — 2026-11-11

主题：语法完备、特性覆盖、开发可用——落地页交互式文档与函数地图随本版发布。

### 语言

- **多 arity 函数**：`(defn f ([x] …) ([x y] …))` 与 `(fn ([…] …) …)` 按实参数分发；零匹配报类型化 arity 错误（含期望 arity 集合）。（L1）
- **解构**：`let` 与 fn 参数支持向量模式 `[a b & rest :as all]`（含嵌套）与 map 模式 `{:keys [x y] :as m}`。（L1）
- **字符串库**：`str-upper` / `str-lower` / `str-capitalize` / `str-replace` / `str-index-of` / `subs` / `str-reverse`（按 char 而非 byte）。（L2）
- **stdlib 修复**：`partial` 修复（`((partial + 1) 2)` → 3）；`first`/`rest`/`last`/`count` 对 nil 安全；`nth` 越界消息含真实索引；`take`/`drop`/`filter` 向量入向量出；`map` 支持多集合。（L3）
- **Common Lisp 形状兼容层** `libs/std/cl.zio`：`defun` / `defvar` / `defparameter` / `labels` / `flet` / `dolist` / `prog1` / `ignore-errors` / `when-let` / `if-let` 等，语义差异点逐项文档化。（L4）
- **语义修复**：`set!` 未绑定符号类型化拒绝（原静默创建）；`(catch type e body…)` 三元形状绑定 `e`（保留 `*error*` 兼容）；宏展开错误 span 回落调用处（原指向展开器源外位置）。（L5）
- **续体边界显式化**：跨顶层 form 调用续体从静默错误行为改为类型化错误（"continuation escaped its run"）；单 form 内 call-cc 语义不变。（L6）

### 探索与文档（开发可用）

- **native 元数据全覆盖**：132 个 native 全部携带签名与文档，`help` 对所有 root 可见符号可用。（L7）
- **特殊形式文档表**：37 个特殊形式在注册表附签名与一句话文档。（L7）
- **探索原语**：`(doc 'sym)`、`(exports 'mod)`；`apropos` 覆盖已加载模块符号；`def` 值绑定与模块级文档提取。（L7）

### 文档与站点

- 落地页文档语料全量重写为 org-mode：入门 / 教程 / 语法参考 / 语言参考 / SICP 指南 / 内置库 / 参与开发。
- **交互式代码块**：页面所有 zio 示例可编辑、可执行（浏览器内真实 WASM 引擎），输出显示在代码块下方；整页共享一个会话，底部常驻 REPL 与代码块互通定义。
- **函数地图**：全量符号（函数/宏/native/特殊形式）可搜索、按类型过滤、看示例并直接运行；符号数据由 `;; doc:` 源码注释构建期导出。
- 形状决策全项文档化：`~`/`~@` 准引用记号（非 Clojure 的 `,`）、`017` 为十进制、无点对与分数、`#{}` 打印形状、`catch` 形状、`format` 占位符、`monotonic-ms` 原点等。

### 性能

- 主锚点 vm_execute_precompiled/sum_loop_unit 全程链 1365 → 431 ns/iter（含二轮 SICP 重构 18 commit：调用协议改造、调用点缓存、Value 32B 装箱、RunState 拆分、fuel 块计费）；bench.sh 冷窗 sum_10M 2469 → 1337ms、fib_30 843 → 670ms。
- 本版无性能回归（0.3 切片逐一对照锚点 ±5% 内）。

### 已知边界（如实声明）

- call-cc amb 嵌套跨帧回溯有恢复点异常——CPS amb 是正式路径（SICP 指南 S7）。
- `#tag` tagged literal、ratio、setf、optional/:key 参数、docstring 形状：本版明确不支持（理由见语言参考）。
- wasm 引擎包随提交重建；页面引擎 URL 携带构建戳防陈旧缓存。

### 升级

- 0.2.x → 0.3.0：`set!` 未绑定符号从静默创建改为报错；`catch` 形状扩展向后兼容。其余可观察差异见上。
