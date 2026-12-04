# 当前里程碑：M0（瘦身、章程、首版语法）

> 总路线见 [roadmap.md](roadmap.md)；语义裁决权威是 [ADR-087](../design/adrs.org#adr-087)（全文 [drafts/adr-087-v1-core-freeze.org](../design/drafts/adr-087-v1-core-freeze.org)）。

## M0 工程线状态（2026-12-04）

| 任务 | 状态 | 说明 |
| --- | --- | --- |
| 合入 `feat/zio-v0.1-s1-s2`（S1/S2 全门验收基线） | 已完成 | `main` 快进至 `5f84d33`：S1 标签化 handle 子句 + S2 动态效应身份与 callable helpers，效应合同全绿合入 |
| 顶层临时目录清理（`.cargo-home/`、`.dsh-tmp/`、`.toolchain-backup/`、`packs.zio`） | 已完成 | 上层 `zios/` 未追踪残留；小文件快照登记于项目 Notes 后删除 |
| `tools/` 过时脚本清理 | 已完成 | `md2org.mjs`、`test-org-cjk.mjs`、`record-vm-baseline.sh`、`test-record-vm-baseline.sh`、`test-benchmark-contract.sh`、`live-lab.{html,mjs}` 删除；基准统一收口 `just bench`；`a01-browser-harness.mjs` 迁为 `langs/cli/tests/browser-harness.mjs`（`bundle_contract.rs` 仍消费） |
| `docs/plan/` 收敛 | 已完成 | `history/`（59 份）与六份并行计划删除，全文在 git 历史；活文档收敛为 `roadmap.md` + `current.md` + `status.md`；语言章节计划迁 `docs/design/`，ESP32 存档迁 `docs/design/drafts/` |
| `contribs/tensor`、`contribs/python` 解耦 | 已完成 | `contribs/python/zio-lang` 退出 workspace（独立 `Cargo.lock` + 独立门禁 `just test-contribs`）；`contribs/tensor` 纯 Python 单测走同一独立门禁；两者源码保留 |
| `justfile` + 统一整合报告 | 已完成 | `just check` / `test-unit` / `test-all` / `test-self-host` / `build-wasm` / `test-contribs` / `bench` / `report` / `release-check`；`tools/verify.mjs` 每次运行产出 `target/reports/latest.{md,json}` |
| CI 对齐 | 已完成 | `.github/workflows/ci.yml` 各步调用 `just`；Python/tensor 独立 job |
| 首版语法文档（语言线，联合裴相） | 待门下复验 | 总纲合并且 M-1~M-4 已核销，`docs/book/` 七章全特性文档集及导读已落盘并通过 21/21 CLI 实跑与 org-lint，待顾门下复验放行 |

## 已知债务（不阻断 M0，登记追踪）

- `clippy::result_large_err` 已加入 lint 白名单：S1/S2 后 EvalError 体积变大（211 处触发，集中 contribs/native）。M1 error 表达层收缩（Box 化）后摘除。
- `docs/blog/`、`docs/design/adrs.org` 正文中的历史语境引用部分指向已清理的 `docs/plan/history/`：全文均在 git 历史，M1 目录规范化时一并改为历史提交锚点。
- 站点 `apps/site/public/data/site-content.json` 为构建产物，随下次 `apps/site` 资产构建刷新。

## 下一步（M1 预告）

1. ADR-087 Phase 2 剩余项 → Phase 3（`/` 路径模块）→ Phase 5（特殊形式 59→18）；VM 单执行面（退场 `interpreter.rs`）。
2. 目录与模块规范（M1 末尾原子 PR）。
3. 历史净化：本地 `git bundle` 冷备份 → Shuzhi Li 二次确认 → 压缩 `main`、清理旧 Tag/Release → `v0.1.0` 首发。

## 工作纪律

行为改动合同先行（红 → 绿）；验收命令、退出码与未测范围如实记录；五门验收纪律见 [AGENTS.md](../../AGENTS.md)。
