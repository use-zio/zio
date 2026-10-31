# loom-tui — OpenTUI 前端(参考实现,未实跑)

Loom 的第四个前端,与 CLI / web 控制台 / Emacs 平级(loom 设计合同 §7):
**zio 实现的 loom 是后端权威,本目录的 OpenTUI 应用只做渲染。**

```
你 ──stdin──▶ loom-tui(Bun + @opentui/react)
                 │ POST /api/chat
                 ▼
             loom serve(zio:会话、预算、render_ui 合同)
                 │ {"reply": …, "ui": [hiccup…]}
                 ▼
              hiccup → <box>/<text> 映射(hiccup.ts)
```

- `hiccup.ts` — hiccup → OpenTUI 元素的纯映射。与 `libs/loom/ui.zio` 和
  `apps/loom/web/index.html` 共享同一份标签白名单纪律:只渲染布局词汇,
  字符串永远是文本,没有原生标记。
- `main.tsx` — 聊天外壳:读 stdin,POST /api/chat,渲染回复与 UI 块。

## 状态

**参考实现,NOT yet run**:本机未装 bun/@opentui,API 命名以
sst/opentui 发布为准。实装时的待办:

1. `@opentui/react` 的真实元素名(`<box>/<text>` 是近似)与 renderer 启动方式;
2. 用 `<input>` widget 替换 readline;
3. 会话续接(当前每回合独立 POST;loom 侧 relay/acp 式续话合同定稿后接入);
4. 把 `smoke-ui.sh` 扩展出 TUI 分支(bun 环境下跑一帧截图断言)。

设计合同:[zio/docs/superpowers/specs/2026-10-31-agent-ui-rendering.md](../../docs/superpowers/specs/2026-10-31-agent-ui-rendering.md)
