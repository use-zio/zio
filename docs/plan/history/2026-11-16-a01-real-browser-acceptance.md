# A01 真浏览器 DOM 验收记录 —— 五站点面 × 真 Chromium（issue #34）

- 日期：2026-11-16
- 基线：feat/issue-33-wasm-bundle-name @ 22e7a7d（wasm bundle 改名 zio_core_bg.wasm → zio_core.wasm 后的构建产物链）
- 构建产物：apps/site/dist（bun run build）；服务 `python3 -m http.server 4199`（127.0.0.1）
- 驱动：ZCode 内置 Chromium（IAB）——真实 DOM/事件/canvas 交互，非 Node WASM 通道
- 同批证据：页面实际加载的引擎资源 `…/wasm/zio_core.wasm?v=bbf965ab…`（performance resource timing 抓取）——改名链端到端

## 五面结果（全部 PASS）

| 面 | 页面 | 交互 | 观测 |
|---|---|---|---|
| REPL 挂载 | /playground/ | 引擎就绪徽标、默认程序执行、`(* 6 7)` 交互执行 | 输出面板 `49` → 追加 `42`；`⚡ 引擎就绪 · 真实 WASM` |
| doc-worker 示例执行 | /reference/functions/str-join/ | 点击示例块「运行」 | 状态「完成」+ 输出 `=> "1-:x"` |
| eval_capture 输出面板 | /agent/ | 运行场景① Tool-Calling 路由 | `.scenario-output` 渲染捕获输出三条（Tool[weather]/Tool[calc]/LLM） |
| 函数地图 canvas 交互 | /map/ | 真实坐标点击 L7 节点 | hash `#node=l7-query` 深链 + 右侧详情面板三段内容 |
| 积木工坊编辑面 | /blocks/ | 点击调色板积木（工作区计块 1）→ 载入预设 → ▶ 运行 | 生成代码面板 5 行程序；`.blk-out` 输出 `你好, 世界` / `("你好, zio" "你好, lisp")` / `[0 2 4 6 8]` |

## 方法与边界

- REPL 文本注入走 CodeMirror contentEditable 的 execCommand 路径（CDP 原生按键不进 CM），其余交互为真实坐标/点击。
- 验收覆盖 issue #34 所列五面；Node 通道 harness（a01-browser-harness.mjs 49/50）在本分支另行全绿，两者互补：Node 证引擎、真浏览器证页面。
- 后续挂账不变项：A02 pinned wasmtime run、fresh-install 资源闭合、长会话回收（feature-matrix Outstanding 节）。
