# Loom CLI

Loom agent 框架自己的前端入口:同一个 `libs/loom` 库,三条命令,无应用层。
设计合同见 [docs/superpowers/specs/2026-10-31-loom-agent-framework.md](../../docs/superpowers/specs/2026-10-31-loom-agent-framework.md)。

## 运行

先构建 CLI,再用仓库根的启动器(它是权限的唯一裁决点:env 可读名、读根、写根):

```sh
cargo build -p zio-cli

# provider 配置:OpenAI 兼容端点,放在 LOOM_ROOT 下
mkdir -p /tmp/loom && cat > /tmp/loom/provider.json <<'EOF'
{"baseURL": "https://api.openai.com/v1", "model": "gpt-4o-mini"}
EOF

export LOOM_ROOT=/tmp/loom LOOM_LLM_API_KEY=sk-...
apps/loom/loom chat --provider-config /tmp/loom/provider.json
apps/loom/loom run  --task "print the sum 1..10" --provider-config /tmp/loom/provider.json --max-turns 3
apps/loom/loom serve --provider-config /tmp/loom/provider.json   # http://127.0.0.1:7512
```

- **chat** — 交互会话,走 loom 预算账本(默认 200 次调用 / 2000 万 micros 上限,可用
  `--max-calls` 等覆盖);无报价的调用按"未观察"记账,不静默免费。
- **run** — 一次性 agent 循环(`libs/loom/agent.zio`,行为表参数化:装配层直接
  构造 `{:complete :execute :max-turns …}`,无全局注入);候选在
  数据根的 `agent/` 下执行,需要 Linux namespaces 的 jail,缺失时诚实拒绝并把
  失败当证据继续。
- **UI 渲染** — 会话携带 `libs/loom/ui` 的 `render_ui` 工具声明;模型可用 hiccup
  数据(`[:tag {"class" "…"} …]`)请求 UI 块,`POST /api/chat` 回复带 `ui` 字段,
  web 控制台渲染(白名单 + 全量转义)。离线验收:`tools/smoke-ui.sh`;
  设计合同见 [docs/superpowers/specs/2026-10-31-agent-ui-rendering.md](../../docs/superpowers/specs/2026-10-31-agent-ui-rendering.md),
  TUI 参考前端在 `tui/`。
- **serve** — 本地 HTTP 面(仅回环地址):`GET /` 是 web 控制台,`POST /api/chat`
  走同一个预算会话,`GET /api/health` 探活。容器部署在反代后面需要绑
  `0.0.0.0` 时,由启动器授予 env 名 `LOOM_PUBLIC_BIND`(值 `1`)放行 ——
  裁决仍在启动器,应用侧不能自开。
- **agents / ask / chat --agent** — 外部 agent 适配器(T2 sidecar):适配器是数据,
  `LOOM_ROOT/agents.json` 描述每个外部 agent(amp/codex/claude…),三种接入模式
  `subprocess`(NDJSON 子 agent)、`acp`(ACP 客户端)、`relay`(loom 作为前端转接,
  会话归 agent 自己);可执行文件由 `LOOM_SIDECARS` 授予,成本按"未观察"记账。

```sh
export LOOM_SIDECARS="$(which codex) $(which claude)"   # 授予的外部 agent 可执行文件
apps/loom/loom agents                                   # 列出适配器
apps/loom/loom ask --agent codex --message "…"          # 一次性转发
apps/loom/loom chat --agent codex --root /tmp/loom      # 整段会话走该 agent
```

agents.json 示例(三种模式各一,omp 条目是**真实 CLI 校准过**的形状 —— v18.14.0
`--mode json` 输出 NDJSON 事件流,回复在 `message.content[].text`,session id 在
`session` 事件的 `id`;`filter-field` 把回复扫描限定在 assistant 帧,防止被杀的
回合把用户 prompt 回声当答案):

```json
{"agents": [
  {"name": "codex", "mode": "subprocess", "executable": "/opt/homebrew/bin/codex",
   "argv": ["exec", "--json", "--skip-git-repo-check", "{prompt}"], "field": "item.text",
   "cwd": "/tmp/loom"},
  {"name": "omp", "mode": "subprocess", "executable": "/Users/me/.bun/bin/omp",
   "argv": ["-p", "--mode", "json", "--no-session", "{prompt}"],
   "field": "message.content.text", "filter-field": "message.role", "filter-value": "assistant",
   "cwd": "/tmp/loom", "timeout-ms": 600000,
   "environment": {"HOME": "/Users/me", "PATH": "/usr/bin:/bin"}},
  {"name": "omp-session", "mode": "relay", "executable": "/Users/me/.bun/bin/omp",
   "resume-argv": ["-p", "--mode", "json", "--resume", "{session}", "{prompt}"],
   "field": "message.content.text", "session-field": "id",
   "filter-field": "message.role", "filter-value": "assistant",
   "cwd": "/tmp/loom", "environment": {"HOME": "/Users/me"}},
  {"name": "gemini", "mode": "acp", "executable": "/usr/local/bin/gemini",
   "argv": ["--experimental-acp"], "framing": "content-length", "cwd": "/tmp/loom"}
]}
```

manifest 的 `environment` 只带值;**键名**由启动器 `LOOM_APP_ENV` 授予(如
`HOME PATH`)。外部 agent 成本不可观测,预算按"未观察"结算。

## 前端

| 前端 | 位置 | 入口 |
|---|---|---|
| CLI | `apps/loom/main.zio` | `apps/loom/loom chat/run/serve` |
| Web | `apps/loom/web/index.html` | `serve` 后打开 `http://127.0.0.1:7512` |
| Emacs | `apps/loom/emacs/loom.el` | `M-x loom-chat` / `loom-run` / `loom-serve`(设 `loom-cli-path`、`loom-provider-config`) |

离线开发:`apps/loom/tools/mock-upstream.py 8099` 起一个脚本化的
OpenAI 兼容上游,provider.json 的 `baseURL` 指向 `http://127.0.0.1:8099/v1`。

## 容器部署

`apps/loom/Dockerfile`(context = 仓库根)按 `Dockerfile.zio` 同配方构建
zio-cli,入口脚本默认指向镜像内捆绑的 mock 上游,开箱可测:

```sh
docker build -f apps/loom/Dockerfile -t loom-web .
docker run -p 7512:7512 loom-web            # http://127.0.0.1:7512(mock 回复)
```

切真实模型(dokploy 面板的环境变量,或 `docker run -e`):

```sh
docker run -p 7512:7512 \
  -e LOOM_LLM_BASEURL=https://api.openai.com/v1 \
  -e LOOM_LLM_MODEL=gpt-4o-mini \
  -e LOOM_LLM_API_KEY=sk-... loom-web
```

镜像 env 里烘焙了 `LOOM_PUBLIC_BIND=1`(经 `LOOM_APP_ENV` 授予),所以
入口脚本可以绑 `0.0.0.0:7512`;外部 agent 适配器(sidecar)不进容器,
线上是纯模型会话面。

## 函数执行实况(teaching trace)

教学端口是第二个观测消费者,授权即开启:

```sh
LOOM_TEACH_MODULES=agent apps/loom/loom serve   # 启动器把这个名字授予 app
```

- 授权后 web 控制台出现"函数执行实况"面板:`POST /api/run` 跑一轮真实
  agent-run,`GET /api/trace?after=N` 游标轮询(省略 after 读全环),
  `GET /api/source?path=…` 取被追踪模块源码(读根内,`..` 拒绝)。
- 白名单 = **调用方模块名**:只监听 `agent` 匹配的模块——循环的判定
  带实参可见,凭据流经的模块(session.zio 等)在端口外。实参按上限
  截断(每参 200 字符、8 个、深度 3),截断有标记。
- 环形缓冲 2000 事件,溢出丢最旧并在每次应答里带 `dropped` 计数。
- 未授权时 `host/trace-since` 与 `POST /api/run` 不存在——诚实拒绝面。
- 离线门:`apps/loom/tools/smoke-trace.sh`(授权→run→游标→CORS→源码)。

groiz 落地页 04 章是同一 trace 合同的第二个消费者:REPLAY 嵌真实离线
trace,LIVE 轮询本控制台(serve 对 `GET /api/trace` 只授予
`https://groiz.lszio.space` 一个跨源读者)。
