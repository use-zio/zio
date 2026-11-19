# §11.4 P7-a 交付闭环验收记录（无 checkout 启动 + 真浏览器禁 JS）

日期：2026-11-19。分支 `feat/lang-semantics`（L1=27d9486、L2=e100e82 之后）。前置：L1/L2 已验收（同日两份记录）；本记录覆盖 next-release-zioge-live-site.md §11.4 的 1-2 两节，第 3 节（记录与合并）即本文件。

## 1. 从交付物启动（§11.4-1）

**新增交付机制**：
- `zio image save` 新旗标 `--kind app --entry NAME --resource NAME=PATH`（langs/cli/src/commands.rs）：app 清单携带 `:entry`；资源文件入容器应用资源区（extra_entries，逐条目 SHA-256 入清单）。
- launcher `--app PATH.zioge`（langs/cli/src/main.rs `run_app_image`）：开箱全校验（open_zioge）→ restore_image → `zio_host::install_image_resources`（新 host 面：`host/resource-read`/`host/resource-bytes`/`host/resource-names`，读容器资源区，ArchiveReader 逐条目摘要校验）→ 清单 `:entry`（回退 ZIO_APP_ENTRY）按 ADR-044 头序解析 → `(entry argv config)`——与源码路径同一调用合同、同一 host 授权面。
- SSR 内容链新候选源（apps/server/main.zio）：`image:data/concepts-graph.json`（容器资源区直读）置于首位；静态资源 statics.zio 先容器后 web-root。
- 打包脚本 tools/build-site-zioge.sh（镜像 = apps/server 源求值 + 概念图 + styles.css 资源）。

**无 checkout 实跑**（/tmp/p7a-run 仅含 zio-cli、zio-experiment-runner、镜像、空 app-root；无源码、无 apps/site/dist、无外置内容目录）：

```
ZIO_APP_ENTRY=main ./zio-cli --app /tmp/p7a-site.zioge --app-bind 127.0.0.1:8099 --app-root /tmp/p7a-run/app-root
→ {"event":"p7b-server-listening","content-path":"image:data/concepts-graph.json","web-root":""}
```

- `GET /` → 302 概念列表；`GET /v/v1/zh/concepts/closures` → 200 语义 HTML（标题「闭包 — v1/zh — zioge 概念」）
- `GET /styles.css` → 200 text/css（**从容器资源区**）
- 内容与资源全部来自镜像；请求期渲染由 Zio（SSR 进程），无 Node SSR、无宿主路径回退、无站点专用镜像格式

**类型化诊断（负向）**：
| 场景 | 结果 |
| --- | --- |
| 缺镜像 | `cannot read /tmp/does-not-exist.zioge: No such file or directory` |
| 版本不匹配（format-version 99） | `unsupported format version 99; expected 1` |
| kind 错误（env 容器给 --app） | `--app requires an app-kind container, this manifest declares Env` |

## 2. 第一个用户动作（§11.4-2，真浏览器禁 JS）

**浏览器**：系统 Chrome 157 headless，`--blink-settings=scriptEnabled=false` + Playwright context `javaScriptEnabled: false`（双重禁用）；1280×900。驱动脚本与截图证据在 /tmp/p7a-evidence/（browser-test.mjs/browser-mv.mjs + 17 张 PNG + 两份 log）。

**闭包实验（closure-sharing-isolation，经原生表单全流程）**：7/7 PASS——
A 首页 302 → 概念列表；B 闭包概念页（零 `<script>`，断言通过）；C 实验页创建表单在场；D 点击创建 → 303 进 `/experiments/<id>` 会话页；E 点击运行步骤 1 → 观察页：退出类别 **Completed**、stdout **1/2/2**（真实 runner 交付）；F 点击重置 → 页面提示「会话已重置」；G 重置后步骤 1 重放仍 Completed。

**原生多值实验（multiple-values-returning，不加载 std.cl）**：8/8 PASS——
M1 values-and-expressions 概念页链接实验；M2 实验页；M3 表单创建；M4 步骤 1 观察 Completed + **stdout 302**（多值被实际绑定并算出预期结果：q=3、r=2 → 3×100+2）；M5 步骤 2 → **0/1/3**（零值、一个 nil、多值三态区分——返回协议而非集合）；M6 步骤 3 → **:end/nil**（多值穿 1000 层尾调用链保值）；M7 步骤 4 → **105**（multiple-value-call 动态拼接 3+2+100）；M8 重置 → 提示 → 重放步骤 1 仍 302。

用户代码只在 P6-b runner 子进程求值（冻结合同不变：host/experiment-* → BoundedProcess）；SSR 进程仅渲染与转发。API 自检保留：**21 PASS / 0 SKIP / 0 FAIL**（selfcheck.mjs，表单层加入后回归通过）——API 自检未替代浏览器验收，两套证据并存。

**多值实验内容**：apps/site/content/experiments/{zh,en}/multiple-values-returning.org（种子 = divmod/hop 两定义；四步如上）；values-and-expressions 概念 v1/v2 双语 `#+EXPERIMENTS` 回指（逗号列表）；concepts-graph.json 重建（7 概念/18 文件/4 实验）。

## 交付形态与挂账

- 表单面：POST /experiments（创建→303 会话页）、GET 会话页、POST /run（200 观察页）、POST /reset（200 提示页）、POST /close（303 回实验页）——`application/x-www-form-urlencoded`，字段域受限 ASCII（含 % 的表单整体 400，不做部分解码）；run/reset/close 与 /api/experiments 共用同一 runner 冻结合同。
- 已知边界（如实）：①meta 面经宿主中转调用的多值不保值（ADR-050 §5 分歧，语言面）；②表单字段域受限 ASCII；③chrome 系浏览器证据（单一浏览器家族）；④实验页 favicon 未入镜像（selfcheck 的最小 web-root 同样没有，/favicon.svg 404——样式与内容完整）。
- 挂账：镜像本身不带 P7-0 build 戳（P7-0 记录既有挂账）；hook 墙钟超时缺口（计划 §11.4 第 3 节提醒——本片启动路径无 hook，挂账不变）；表单会话无认证（P7-b 匿名会话归属）。

## 结论

§11.4 第 1、2 节完成：从交付物启动（无 checkout）+ 真浏览器禁 JS 的闭包实验与原生多值实验全流程通过并留证。此片不推进候选版本、不打 tag、不发行（§11.4 第 3 节）。
