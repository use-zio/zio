# 0.5 战役验收记录 —— main-only 收敛 + 能力包 + FFI 前缀 + MCP 实测

- 日期：2026-11-15
- revision：zio main `3ccd377`（PR #38 合并后）；本记录所在提交为验收修订；整合门禁终跑于 `3ccd377`（结果见 §一前终跑行）
- 工作区：本地检出 /Volumes/Data/Projects/zios/zio，工作树干净（除本记录提交）
- OS/CPU：macOS 25.6.0（Darwin 25.6.0），arm64
- 工具版本：rustc 1.99.1（58cf8f9c3）、cargo 1.99.1、node v26.13.0、python3 3.9.6（/usr/bin/python3）、GNU bash 3.2.57
- profile：测试为 dev profile（`cargo test --workspace`，CI 同款）；发行树验收为 release profile（tools/install.sh）
- 全部本地测试命令均带 `RUST_MIN_STACK=134217728`

## 终跑：整合门禁（CI 同款全量）

`RUST_MIN_STACK=134217728 cargo test --workspace`（CI 同款命令，不含 --all-features；zio-lang 的 pyo3 extension-module 与 --all-features 不兼容，见 CONTRIBUTING 待补注）on `3ccd377`：**退出码 0，68 个测试套件全绿，0 失败**（自举固定点等长跑用例含内）。

## 一、仓库收敛（T0）

| 项 | 结果 |
|---|---|
| zio：feat/0.5-docs-platform 经 PR #26 并入 dev，dev（602628a）并入 main（merge 2490482，与 origin/dev 树零差异） | 完成 |
| 0.5.0 全链 bump（Cargo.toml workspace + 内部依赖 ×4、Cargo.lock、npm 两包、CHANGELOG 升格 0.5.0）| 完成 |
| tag `v0.5.0` 打在 main 并推送 | 完成 |
| dev 分支删除：zio（远端+本地）、外层 zios、groiz（merge 0b2be97 后删）、loom（远端仓库新建 use-zio/loom private，main 09b7278） | 完成 |
| CI 触发收敛：zio ci.yml 与 groiz ci.yml `branches: [main]`；loom 子模块跟踪 main | 完成 |
| 外层部署文档 main-only 化（zio plan/deployment.md + 外层 README.org） | 完成 |

### 发布管线状态

- `release.yml` dry-run 实测（`gh workflow run release.yml -f tag=v0.5.0 -f dry_run=true`，run 43665788966）：**4 秒失败**——GitHub Actions 报 "recent account payments have failed or your spending limit needs to be increased"。**账户级阻塞，需仓库所有者在 GitHub Settings → Billing & plans 处理**；同一阻塞影响所有 workflow（含 push main 触发的 CI）。
- billing 修复后的重触发命令：`gh workflow run release.yml -f tag=v0.5.0`（tag 已在 main 上，workflow 支持 dispatch 按 tag 构建）。
- 本地 release-profile 验收（代替 dry-run 的本地部分）：`RUST_MIN_STACK=134217728 bash tools/install.sh /tmp/zio-release-accept` → 安装成功；`bash tools/smoke-toolchain-artifacts.sh /tmp/zio-release-accept` → `PASS installed manifest component sizes and hashes` + `PASS toolchain artifacts: save/inspect/run, grants, canary, compile, bundled apps`，退出码 0。
  - 验收中发现并修复：`install.sh` debug 档在 macOS bash 3.2 下 `"${CARGO_FLAGS[@]}"` 空数组 + `set -u` 崩溃（unbound variable）；修复为条件展开（该修复随 main 分支发布）。

## 二、能力包（T1，PR #29）

| 门 | 命令 | 退出码 | 结果 |
|---|---|---|---|
| harness 合同 | `cargo test -p zio-core --test harness_contract` | 0 | 19 passed（含 capability_set_union_and_from_bits） |
| MCP 合同 | `cargo test -p zio-mcp` | 0 | 9 passed（含 create_session_grants_several_capabilities） |
| 插件合同 | `cargo test -p zio-cli --test plugins` | 0 | 4 passed |
| 示例合同 | `cargo test -p zio-cli --test example_contract` | 0 | 2 passed |
| 示例实跑 | `cargo run -p zio-cli -- --lib-dir . examples/interop/issues-plugin.zio` | 0 | manifest 输出 + `capability probe: symbol not found: host/getenv`（fail-closed 如实分层）+ `issues plugin done` |

## 三、FFI（T2，PR #27/#28/#30）

| 门 | 命令 | 退出码 | 结果 |
|---|---|---|---|
| py sidecar 合同 | `cargo test -p zio-py`（worktree 实跑） | 0 | 6 passed（真 /usr/bin/python3：往返/math.gcd/json.dumps/异常保型/unserializable/close+重启） |
| pyo3 单测 | `cargo test -p zio-lang`（worktree 实跑） | 0 | 13 passed |
| pyo3 真机 | maturin 1.16.0 + venv（Python 3.9.6）`maturin develop` + python 脚本 | 0 | A–K 场景全过（持久会话/capture/异常/fail-closed/reset） |
| py 接线 e2e | `cargo test -p zio-cli --test py_bridge` | 0 | 2 passed（app 路径真 sidecar：eval/call/持久/close + engines :py true + 半授权拒绝） |
| lean 构建 | `cargo check -p zio-cli --no-default-features` | 0 | js-engine/host-platform/py-bridge 三 gate 可拆 |
| clippy（CI 同款 allow 表 35 项） | `cargo clippy -p zio-host -p zio-cli -p zio-py --all-targets -- -D warnings …` | 0 | 绿 |
| fmt | `cargo fmt -p zio-host -p zio-cli -p zio-py --check` | 0 | 绿 |
| LSP | `python3 tools/lsp_probe.py` | 0 | all language-service checks passed |

## 四、MCP 实测（T3，PR #38）

命令：`cargo build -p zio-mcp && node tools/mcp_live_test.mjs`（target/debug/zio-mcp，stdio 行分隔 JSON-RPC）

结果：**11/11 探针全过**（退出码 0）——

1. initialize 协商 2025-06-18 + serverInfo zio-mcp 0.5.0
2. tools/list 暴露 8 工具
3. create_session 返回会话 id
4. 坏 eval（`(nth [10 20 30] 7)`）→ 类型化错误（kind=Custom，index out of bounds）而非崩溃
5. `(doc 'nth)` 文档流进信封（10 行）
6. 修复后同会话复跑返回 20
7. 多能力 create_session（FileWrite+FileRead 组合）被接受
8. 同 run 内 spit/slurp 往返成功
9. 预算熔断（fuel 5000 + `(loop [] (recur))` → typed error "step ceiling reached"）
10. close_session 拆除
11. 拆除后 eval → transport error -32000 session not found

OBS（不进门禁，已知缺口）：跨 run 文件持久性缺失——Session 每 run 重建 BufferIoHost，FileWrite/FileRead 授予与基座矛盾（issue #31）。

Agent 操作能力的判定：多轮"执行→读错→查文档→修复→复跑"流全程在 MCP 信封内完成，agent 可编程消费（类型化错误 + doc 输出 + 值信封三件套可解析）。真实 LLM 驱动（loom agent-run）：**未运行**——需要 LOOM_LLM_API_KEY 与端点，本次未提供；loom 侧既有 smoke-trace.sh / mock-acp-agent.py 路径未在本战役重跑。

## 五、issue 回流（gh issue create，use-zio/zio）

| # | 标题 | 来源 |
|---|---|---|
| 31 | [harness] Session 文件基座 per-run 重建——FileWrite/FileRead 授予与基座矛盾 | MCP 实测 |
| 32 | [ffi] js/ 双家族统一（ZIO-030/031） | ffi.org 设计挂账 |
| 33 | [wasm] 引擎 bundle 命名统一 zio_core_bg.wasm → zio_core.wasm | feature-matrix 挂账 |
| 34 | [site] A01 真浏览器 DOM 验收挂账（49/50） | feature-matrix 挂账 |
| 35 | [wp-08] rs/ 声明式 cargo 依赖设计草稿 | ffi.org 挂账 |
| 36 | [pyo3] zio-lang PyPI 发布面 | T2 挂账 |
| 37 | [refactor] Process::start_trusted_backend 提 pub——zio-py 复用受信后端 spawn | zio-py 实现报告 |

## 六、未运行／待验收（如实声明）

- **真实发布**：v0.5.0 tag 已打，release.yml 因 GitHub billing 阻塞未跑（dry-run 与真实均被阻）；billing 修复后 `gh workflow run release.yml -f tag=v0.5.0` 重触发，四个发布面（crates/npm/ghcr/gh-release）产物待发布后验收。
- **CI（GitHub Actions）**：同 billing 阻塞，push main 与全部 PR 的 CI 未在远端跑过；本地已以 CI 同款命令（cargo test --workspace + fmt + clippy allow 表）覆盖。
- **A01 真浏览器验收**：未运行（issue #34）。
- **loom 真实 LLM agent 抽测**：未运行（无 key）。
- **Dokploy zio-dev 栈删除**：手动步骤，未执行（dev 分支已删，栈失去跟踪目标）。
- **PyPI 发布**：未运行（issue #36）。

## 七、适用边界

- 本记录的 MCP 实测基于 zio-mcp 的行分隔 JSON-RPC（非 Content-Length framing）与 2025-06-18 协议版本；其他 MCP 客户端（Content-Length framing、其他协议版本）未实测。
- py/ 实测解释器为 /usr/bin/python3 3.9.6 纯 stdlib 路径；三方包（numpy 等）未实测。
- pyo3 实测为 macOS arm64 framework Python；Windows/Linux wheel 未构建。
- CapabilitySet union 的 MCP 侧仅验证 FileWrite/FileRead 组合；Network/ProcessSpawn/JsEngine 组合未实测（host 平台面不在 zio-mcp 会话内）。
