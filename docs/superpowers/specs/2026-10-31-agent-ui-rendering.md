# Loom UI:agent 渲染交互的设计合同

日期:2026-10-31。状态:**v1 已实现并通过离线验收**(web 渲染器 +
render_ui 提取 + 端到端 smoke);TUI/OpenTUI 前端为参考实现,未实跑。

上游:[loom 设计合同](2026-10-31-loom-agent-framework.md) §7(前端与展示);
边界遵守 zio `AGENTS.md`:UI 逻辑不进 core、不进通用库——本文所有实现都在
`libs/loom/ui.zio`(框架的渲染**合同**:数据形状、校验、工具声明)与
`apps/loom`(渲染器)。

## 1. 定位与一句话合同

**Agent 通过一份数据向开发者渲染,N 个前端消费同一份数据。**

- 数据形状是 hiccup:`[:tag {attrs} child …]`——keyword 标签、可选 attrs
  map、节点或纯字符串子节点。数据即合同,前端各自解释,agent 永远不写
  标记语言。
- Lisp 宏是人体工学层:`defui` 定义组件(每次调用校验返回值),
  `ui` 在宏展开期校验字面 hiccup——坏的形状编译期失败,不是渲染期。
- 白名单 + 全量转义是安全边界:标签白名单(`ui--allowed-tags`)、属性
  只有 `class`、字符串永远转义。模型能组合布局,不能注入脚本或原生 HTML。

## 2. 数据形状与 JSON 边界

规范 hiccup 是 keyword 标签;但模型的 tool-call 参数走 JSON,带不了
keyword。约定:

- **规范层**(校验、渲染、组件):只认 keyword 标签(`ui-node?`)。
- **线格式层**(from-reply 边界):`ui--normalize` 把 string 标签转为
  keyword 后再校验。数据向量(如 `["a" 1]`)会被规范化成未知标签并在
  `ui-valid?` 处拒绝——证据,而不是静默透传。
- `map` 在 zio 返回 list:hiccup 的子节点集合同时接受 list 与 vector
  (组件用 `map` 生成子节点是常态)。

## 3. 模型面:render_ui 工具

`tool-spec` 是 OpenAI 兼容的工具声明;调用方把它放进 session 的 tools
向量(`loom serve` 已默认携带,CLI `chat` 同样携带但只打印提示)。
`from-reply` 按次序提取:

1. `render_ui` tool call——arguments 携带 `ui`;
2. 消息 content 解析为 JSON 对象且含 vector 的 `"ui"` 键(`{"text" …
   "ui" …}` 形状,`text` 成为回复正文)。

无效 hiccup 不渲染,返回 `{:ui-error …}` 证据;纯文本回复提取结果为 nil。
渲染永远在前端——本模块不执行模型发来的任何东西。

## 4. 参考组件与宏

`panel`(标题+主体)、`kv`(键值表)、`metric`、`code-block`——组件接受
keyword/string 双形 props(模型参数是 string 键)。`defui` 组件合同:
返回值每次调用都过 `ui-valid?`,坏组件响亮失败。

## 5. 前端(一个合同,三个渲染器)

| 前端 | 位置 | 状态 |
|---|---|---|
| Web 控制台 | `apps/loom/web/index.html` `renderHiccup` | **已实现**;标签白名单在 zio 侧与 JS 侧各有一份,textContent-only |
| TUI(OpenTUI) | `apps/loom/tui/`(独立 Bun/Node 应用,消费 `loom serve` 的 HTTP 面) | **参考实现,未实跑**;hiccup → `<box>/<text>` 映射 + chat 循环,依赖 @opentui/react |
| Emacs | `apps/loom/emacs/loom.el` | 未开始;可先 pretty-print hiccup |

OpenTUI 前端的放置:它不是插件也不是 sidecar——它是与 CLI/web/Emacs
平级的**前端宿主**(loom 设计合同 §7 的第四个前端),经 loom serve 的
HTTP 面消费会话与 UI 数据;loom(后端权威)不依赖它,它离线不可用即
显式降级为纯文本。选 OpenTUI 而非自研 TUI 的理由:布局(Yoga)与终端
渲染已解决,loom 只贡献 hiccup 映射这一层薄胶水。

## 6. 证据

- `langs/cli/tests/libs/ui.zio` 合同(lib_contract.rs 注册,32 个 PASS
  标记:节点形状/转义/白名单/defui/组件/提取)。
- `apps/loom/tools/smoke-ui.sh`:真实 `loom serve`(启动器授权)+
  mock 上游 → `/api/chat` 对 ui-demo 回复返回 hiccup、对普通回复不返回;
  2026-10-31 实跑通过。
- 模块化加载:`(require :libs.loom.acp)` / `(require :libs.loom.ui)` 实跑
  通过(acp.zio 曾引用未定义的 `loom--contains`,本次以自含
  `acp--contains?` 修复)。

## 7. 开放问题

- OpenTUI 实装的会话续接(当前参考实现每回合独立 POST;relay/acp 式
  续话待前端合同定稿)。
- Emacs 渲染(hiccup → org 文本或 eww)。
- `ui_error` 的前端呈现规格。
