# apps/server — P7-a「通用路由与 SSR 协议基座」应用侧

一个 Zio 应用：经既有 `host/http-listen` / `host/http-next` / `host/http-reply`
natives 服务**语义 HTML 页面**——星图壳下的全站页面（`site.zio`，数据是
`data/star-graph.json` 等构建产物）与版本化的概念／实验页面（内容源是只读的
`apps/site/public/data/concepts-graph.json`：7 概念 / 4 实验 / v1+v2 版本目录 /
zh+en 双语）。页面正文不依赖 JS：禁用 JS 时仍可读、可导航、可执行实验步骤；
星图壳另带客户端脚本，只负责画布、主题与抽屉。

## 启动

```sh
cargo build -p zio-lang
ZIO_APP_ENTRY=main target/debug/zio \
  --app apps/server/main.zio \
  --app-bind 127.0.0.1:8080 \
  --app-root /tmp/some-app-root \
  --app-web-root apps/site/dist        # 或任何含 data/concepts-graph.json 的目录
```

- `ZIO_APP_ENTRY=main`：launcher 以 `main` 为入口函数（launcher 合同，见
  `langs/cli/src/main.rs` 的 `run_app`）。
- `--app-bind`：监听地址（launcher config 的 `:bind`；缺省 `127.0.0.1:8080`）。
- `--app-web-root`：静态资源根，同时是内容源默认位置
  （`<web-root>/data/concepts-graph.json`）。站点构建产物（`apps/site/dist`）
  把 `public/` 原样带入 `dist/`，所以 dist 天然满足；自造最小 web-root
  （如 selfcheck 所为）也可以。
- 内容路径覆盖顺序：launcher config `:content-path` →
  `--args --content=<路径>` → `<web-root>/data/concepts-graph.json` →
  `<app-root>/data/concepts-graph.json`。全部失败则启动期报错退出（非零）。
- 启动成功后经 `host/stdio-write` 落一行 NDJSON 日志
  （`{"event":"p7b-server-listening",...}`），集成时可 grep。

### 从交付物启动（无 checkout，§11.4-1）

```sh
apps/site/scripts/build-site-zioge.sh -o /tmp/p7a-site.zioge     # 打包 app 镜像（含概念图与静态资源）
target/release/zio \
  --app /tmp/p7a-site.zioge \
  --app-bind 127.0.0.1:8080 \
  --app-root /tmp/some-app-root                      # 无 --app-web-root：内容与资源全部来自镜像
```

- 镜像 = app 清单（`:entry main`）+ 求值后环境 + 容器资源区
  （概念图、样式；下文的本地验证另包含 favicon 和 PNG）。launcher 以清单 `:entry` 为入口，开箱校验后
  restore，`host/resource-read` / `host/resource-bytes` / `host/resource-names`
  从容器资源区取内容与静态资源；runner 二进制须与 runtime 同目录
  （或 `ZIO_EXPERIMENT_RUNNER` 指定）。
- 类型化诊断：缺镜像 → `cannot read …`；格式版本不符 →
  `unsupported format version N; expected 1`；env 容器给 `--app` →
  `--app requires an app-kind container`。
- 无 JS 表单面：实验页有创建表单，会话页逐步运行/观察/重置/关闭
  （`POST /experiments` 一族，语义 HTML 响应）；JSON API
  （`/api/experiments` 一族）同一 runner 合同，两条路径并存。

## 路由表（页面，语义 HTML）

| 路由 | 说明 |
| --- | --- |
| `GET/HEAD /` | 星空首页：六个一级星球（组织模型见 `docs/design/site-star-map.org`，数据是 `data/star-graph.json`）；没有脚本时星空舞台整块不占位，星球卡片就是入口；旧首页（hero + REPL + 快速开始）在 `/welcome/` |
| `GET/HEAD /search?q=…` | 全站搜索结果页：数据是 `data/search-index.json`（标题每命中一个关键词 2 分，摘要／id／关键词 1 分，全部关键词命中才算）；顶栏搜索框的无 JS 落点 |
| `GET/HEAD /manual/` | 手册落点页：分册（教程／语法／库参考／兼容层）与各册章节 |
| `GET/HEAD /v/<ver>/<lang>/concepts` | 构想落点页：带摘要的概念清单——该版本概念目录全部 id（正文条目 ∪ 本版图边引用，含继承概念）；默认面在星图里，正文另列星球的入口页 |
| `GET/HEAD /v/<ver>/<lang>/concepts/<id>` | 概念页：`<article>` 逐字嵌入内容源渲染 HTML；版本/语言切换条；前序/后续（prerequisite 关系边）；实验链接 |
| `GET/HEAD /v/<ver>/<lang>/experiments/<id>` | 实验页：正文（种子代码 + 步骤命令已在 `<pre><code>`）+ 步骤总览表（步骤/预期观察）+ 无 JS 执行会话表单；执行走下面的 API。概念／实验页的规范地址带结尾斜杠，页面内生成的链接都指向它 |
| `GET/HEAD /<无前缀路径>` | 无 `/v` 前缀 = 默认版本/默认语言（如 `/concepts`、`/experiments/<id>`） |
| `GET/HEAD <星图节点路由>` | `site--dispatch` 按星图节点分发站点页面：`/intro/…`、`/tutorial/<章>/`、`/syntax/<章>/`、`/reference/…`（库参考、函数地图 `/reference/functions/<slug>/`）、`/tools/…`、`/blocks/…`、`/playground/`；共用星图壳（顶栏六星球 + 左栏结构树 + 右栏目录与关系） |
| `GET/HEAD <其他路径>` | web-root 静态资源，Content-Type 按扩展名；未命中 404 unknown-route |

版本/语言切换的显式标注（不做静默回退）：

- 语言：同概念另一语言有译文 → 链接；没有 → 「en（该语言无此翻译）」
  （计划 §8.3：回退语言必须显式标注）。
- 版本：同概念在目标版本目录里存在 → 链接；不存在 → 「v1（该版本无此概念）」。
- 继承概念：v2 目录含 v1 未重写条目（catalog.v2=7 > v2 正文条目 6），页面
  解析向 ≤ ver 的最近版本回看正文并显式标注「正文沿自 v1」；**语言维度
  永不回退**。

## 路由表（API，JSON；实验执行）

| 路由 | 说明 |
| --- | --- |
| `POST /api/experiments` | body `{experiment, version, lang}` → 201 `{session, …}`；实验源码服务端取材（种子节 zio 块），客户端永不允许提供路径或镜像 |
| `POST /api/experiments/<id>/run` | body `{step}`（步骤号，服务端取该步 zio 代码）或 `{source}`（客户端 zio 覆盖，≤64KB）→ 200 `{result: {value, exit-class, …}}` |
| `POST /api/experiments/<id>/reset` | 重置会话 → 200 `{reset: true}` |
| `POST /api/experiments/<id>/cancel` | 取消 → 200 `{cancelled: true}` |
| `DELETE /api/experiments/<id>` | 关闭并移除 → 200 `{closed: true}` |
| `GET /api/experiments/<id>` | 状态/最近观察（observe）→ 200 |

会话表（id → handle 记录）在应用内存，由 pump 循环以不可变映射线程化
（运行时单线程）。会话 id = `sha256(random(32B) ‖ clock-ms)` 的 64 位 hex：
熵主源是 `host/random-bytes`（OS 随机源，256 bit ≥ 128 bit 要求），时钟只作
次要混合；sha256 即现成的「字节 → hex」编码通道。

### 宿主 natives 冻结合同（本片按契约调用）

```clojure
(host/experiment-create {:seed-source "…" :budgets {...}})  ; → handle（不透明对象）
(host/experiment-run handle name source)                    ; → {:value … :exit-class … …}
(host/experiment-observe handle) / (host/experiment-cancel handle)
(host/experiment-reset handle) / (host/experiment-close handle)
```

- `:budgets` 当前为 `{:fuel 1000000 :max_duration_ms 60000}`，字段和 MCP
  实验预算合同一致；其他预算沿用 runner 默认值。
- natives 缺失（unknown-native）或调用失败统一 503 `native-unavailable`，
  detail 带原始错误串；页面路由不依赖这些 natives，不受影响。

## 错误码（类型化错误页，JSON+HTML 双形；4xx 非 500）

| code | HTTP | 触发 |
| --- | --- | --- |
| `unknown-version` | 404 | 版本不在版本目录 |
| `unknown-concept` | 404 | 概念/实验 id 不在该版本目录（如 v1 无 numbers-and-precision） |
| `lang-missing` | 404 | 该语言无此内容译文（含未知语言段） |
| `unknown-route` | 404 | 页面/资源未命中 |
| `method-not-allowed` | 405 | 页面只收 GET/HEAD；API 按端点要求（响应带 `allow` 头） |
| `path-escape` | 403 | `..` 段（原始或编码变体）、解码引入的 `/` 与 `\` |
| `bad-request` | 400 | 非法百分号转义、非 JSON body、控制字符 |
| `unknown-session` | 404 | 实验会话不存在/已关闭（API 侧） |
| `native-unavailable` | 503 | 宿主 natives 缺失或失败（API 侧） |
| `backend-failed` | 500 | 未分类异常（不应出现，出现即缺陷） |

`/api/*` 走 JSON 形态（`{"error","status","path","detail","hints",…}`）；
其余走语义 HTML 形态（`data-error` 属性 + 结构化 `<dl>`）。请求路径回显
一律过 HTML 转义。

## 安全要点

- 静态路径：逐段百分号解码后拒绝 `..`、`.`、解码引入的 `/` 与 `\`、控制
  字符；未编码的 `..` 段同样拒绝。selfcheck 覆盖原始与编码变体七种。
- 读文件只经 `host/read-bytes` + launcher 的读根白名单（web-root 授权），
  宿主侧越权拒绝落 404，不区分回显。
- 客户端输入（POST body）只进 JSON 解析与长度校验；实验源码永远服务端
  取材，`{source}` 覆盖是唯一的客户端代码通道且封顶 64KB。
- 全部插值（标题、id、路径回显）过 `html--escape`。

## 自验证

`--image` 与下文的镜像资源覆盖来自 P7-a 的本地工作区验证，依赖配套的自检和打包脚本改动。源码模式是当前提交可直接使用的自检入口。验证范围见版本计划（原 docs/plan/history/next-release-zioge-live-site.md「官网加载版本化 zio 产物审查提案」，git 历史 `5f84d33`）。

```sh
cargo build -p zio-lang -p zio-host --bin zio --bin zio-experiment-runner
node apps/server/selfcheck.mjs
```

默认模式从源码和临时 web-root 启动。镜像模式使用 `apps/site/scripts/build-site-zioge.sh`
打包，将 runtime 与 runner 暂存到镜像所在目录，主实例仅依赖产物和显式 app-root，
直接从镜像读内容和静态资源。本地验证用 `node apps/server/selfcheck.mjs --image` 启动镜像模式。两种模式均经真实 HTTP 验证 SSR、版本／语言、独立
runner 执行、步骤间状态、重置和关闭；镜像模式另外逐字节比对 PNG。OIDC 的辅助
实例沿用源码入口和本地 provider 夹具。本自检覆盖 HTTP 行为，浏览器验收另有记录。

## 模块结构

```
apps/server/
  main.zio         入口（launcher config → 内容加载 → http-listen → pump 循环）
  router.zio       路径解析（逐段解码与穿越拒绝）+ 页面/API 分发
  content.zio      concepts-graph.json 加载、版本目录索引、继承解析、实验种子/步骤代码抽取
  html.zio         SSR 渲染（页面骨架、切换器、概念页/落点页/实验页）
  site.zio         星图壳与站点页面族（首页星图、节点路由、手册、函数地图、搜索）
  errors.zio       类型化错误页（JSON+HTML 双形）
  statics.zio      静态资源（扩展名 Content-Type，web-root 读字节）
  experiments.zio  实验 API + 会话表 + host/experiment-* 冻结合同调用
  sessions.zio     匿名会话与用户状态
  cache.zio        公共 SSR 渲染缓存
  oidc.zio         OIDC 与 Basic Auth 过渡登录
  selfcheck.mjs    黑盒自验证脚本（无外部依赖）
```

## 边界与已知事项

- 实验页的原生表单支持无 JS 执行、观察和重置，浏览器证据见
  P7-a 交付闭环（原 docs/plan/history/next-release-zioge-live-site.md，git 历史 `5f84d33`）。
- 站点镜像已切换到 zioge SSR 壳（Astro 构建期已退役，见
  architecture-reset C02，git 历史 `5f84d33`）；镜像自检用于验证本地启动链。
- 上游 stdlib 缺陷（已在 content.zio 注释登记）：`(into <列表> <向量>)` 会经
  `(rest <向量>)` 无限递归挂死（into 的列表分支只在 from 为列表时终止于
  nil）。本片以「先 `(into [] …)` 落向量再合并」绕开，未触碰 `langs/**`。
