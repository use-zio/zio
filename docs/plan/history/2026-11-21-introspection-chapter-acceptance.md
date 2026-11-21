# 自描述章验收记录（语言战役第一片之三）

- 日期：2026-11-21
- 章节：language-design-review.org 第 13 章「读者点开 total-bytes 时，应该看到哪份定义？」（逐章计划「自描述」行）
- 源码修订：feat/cl-binding-forms @ 95716de（与 VM 章验收同一工作树）
- 工作区限定：zio 主仓独立分支工作树；apps/server/selfcheck.mjs 与 tools/build-site-zioge.sh 的 P7-c 未提交改动全程未混入
- OS／CPU：macOS 26.6.2／Apple Silicon（arm64）
- 构建模式：debug（CLI 实跑 + 合同测试）
- 运行 profile：编译面（脚本 `zio -` stdin、`zio image save/run`）；合同面 AST（query_contract 既有）
- 依赖规则：ADR-047（单一文档模型）、ADR-021（VM 唯一权威面）、ADR-044（Lisp-2 查询序）

## 逐章计划验收项与实测结果

| 计划验收项 | 实测 | 结果 |
| --- | --- | --- |
| 重定义带注释的函数，比对查询与实际调用 | CLI `zio redef.zio`（v1 注释文档 + `(def saved-total total-bytes)` → 重定义 v2 → 两面 describe + 实调） | ✅ `[["…(v1)" 10] ["…(v2)" 20] ["…(v1)" 10] [9 13 9]]`——当前名查询得 v2 文档、调用得 v2 行为；旧引用查询得 v1 文档、调用得 v1 行为（10）；修订身份 9/13/9（saved 保留 v1 修订） |
| 用可观测副作用验证查文档不会执行目标 | 编译面 CLI 探针（defn 体 set! + describe）+ query_contract | ✅ 编译面 `["doc-read" 0]`（doc 读到、副作用 0）；query_contract 10 测试全过（native 计数 0、loader 计数 0、`query-touched` 保持 0、examples 不执行） |
| 从旧发行镜像读取文档 | CLI `zio image save v1.zio --root total-bytes` → `image run --eval "(describe-symbol 'total-bytes)"` | ❌ **挂账缺口**：恢复面 `:documentation :unknown :source nil :doc nil`，调用行为保留（=10）但注释/修订身份/来源丢失；见下「镜像面缺口」 |

## 既有合同覆盖（对账）

| 合同 | 覆盖点 | 结果 |
| --- | --- | --- |
| `query_contract::documentation_keeps_original_revision_across_redefinition_and_aliases` | 旧引用保旧修订/文档，新名新修订新签名（AST 面） | 过 |
| `query_contract::queries_do_not_invoke_targets_examples_or_module_loaders` | 查询零副作用（native/loader/示例三探针） | 过 |
| `query_contract::defun_bindings_resolve_through_the_function_slot_with_source_docs` | Lisp-2 查询序 + 会话 defun 文档 | 过 |
| `query_contract::query_semantics_are_shared_by_ast_meta_and_explicit_vm` | 查询语义三面共享 | 过 |
| `zioge_contract::restored_modules_answer_doc_queries_without_source_checkout` | **模块**函数镜像往返文档可用（P1c bind 钩子） | 过 |

## 会话函数编译面文档挂载（本轮实证）

- 非文件头注释：`(def seed 0)\n;; doc probe compiled face\n(defun f [x] x)` → `:doc` = `"doc probe compiled face"` ✅
- `;; ─` 强制包含：文件头位置的注释块加 `─` 分隔线后文档可用 ✅
- 文件头注释不并入首个定义：`doc_block` 的 `begins_file` 规则，双面一致（query_contract `plain_comment_docs_are_equivalent_and_headers_and_inner_functions_do_not_inherit_them` 对拍）——初探 `:doc nil` 系该既定约定所致，非分歧

## 镜像面缺口（挂账，use-zio/zio#66）

**现象**：`zio image save` 存会话 defn → `zio image run --eval (describe-symbol …)` 得 `:documentation :unknown :source nil :doc nil`；同 eval 内先调用再查询仍 nil；调用行为本身保留（旧体 =10）。签名 `:params` 保留。

**证据链**（本记录工作树实测 + 只读追踪）：

1. `image save` 存下的 function 节点 payload = `{body, env, params, rest}`（AST 形状；graph.json 实测，无 module 节点、body 子节点无 span 字段）
2. 根因：`langs/cli/src/commands.rs` 的 image 生命周期求值入口（save 的程序求值与 `run --eval` 表达式）用 `bootstrap::eval_source`——**AST 面**；而 ADR-021 规定 VM 是唯一权威执行面（脚本/REPL/主路径均 run_source）
3. 后果链：AST 面函数 `compiled=None` → save 走 `image/mod.rs` 的 AST 分支 → body 序列化丢 span → 恢复后 `describe_value` 走 `ast_source` → span 无 source_id → `:unknown`；编译面函数（模块 require 路径）带 compiled 闭包 → `compiled_payload` 携带模块 wire（含源文本）→ 恢复时 P1c bind（restore.rs:133-142）→ 文档可用（zioge_contract 已证）
4. 修复方向：image 生命周期三处 `eval_source` 调用点改 `bytecode::run_source`（ADR-021 对齐），使会话函数以编译形状入图、走既有 P1c bind 路径；改动涉及镜像节点形状（AST function 节点 → 编译 payload），需 image/zioge 合同全量复跑，不随本轮验收热修

**口径**：第 13 章正文承诺「定义及修订身份、签名、注释和来源形成随制品交付的描述」——签名与行为已随制品交付，注释/修订身份/来源对**模块**制品成立、对**会话**制品暂不成立。挂账修复后按本记录复跑补证。

## 测量边界

- 会话函数文档挂载与文件头规则在编译面（stdin 脚本）实证；REPL 面同链未单独复跑（同 run_source 入口）
- 镜像取证用 `--root` 显式存函数绑定；默认 root（程序结果）路径不在本章范围
- 「查询与实际调用」对照中修订身份以 SourceMap revision 计数呈现（9/13/9 为进程内注册序，非稳定编号；断言用「saved＝v1≠v2」关系而非绝对值）
