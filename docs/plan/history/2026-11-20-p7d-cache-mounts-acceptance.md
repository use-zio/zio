# §11.3 P7-d 交付验收记录（缓存与多镜像选择）

日期：2026-11-20。分支 `feat/lang-semantics`（L1=27d9486、L2=e100e82、§11.4 P7-a=65ba37a、P7-b=4fd772c 之后）。覆盖 next-release-zioge-live-site.md §11.3 P7-d 行与 §8.3 缓存/版本合同。

## 交付面

- **cache.zio（新）**：公共 SSR 渲染缓存——键 =（内容摘要, 版本, 语言, 路由 kind, id, 渲染器修订）；FIFO 容量 64（victim 不承诺顺序，上限本身是合同）；个性化页（/session、实验会话页）由构造不进缓存。
- **content.zio 挂载注册表**：主内容源固定别名 main（摘要 = 图字节 SHA-256，字节随挂载保存）；附加挂载由宿主在 `<app-root>/images/mounts.json` 声明（受限 JSON 数组、别名 [a-z0-9-]{1,32} 且 ≠ main、路径须相对且无 .. 段）；任一条目无效/不可加载 → **启动期错误退出（fail-closed）**；激活挂载由 `<app-root>/images/ACTIVE`（纯文本别名）指名，每次请求解析，缺失/空白/未知别名 → 保持当前（fail-closed 不拒服务），切换落一行 NDJSON `p7d-mount-active`。
- **会话钉定**：实验会话创建时把条目与内容摘要钉入记录（API 与表单两创建点同合同）；运行素材只从钉定条目取——镜像切换后旧会话步骤/观察语义不静默升级；创建/运行应答带 `content-digest`；会话页头显示钉定摘要。
- **路由与响应头**：公共页 `x-zio-content-digest` + `cache-control: public, max-age=60`；个性化页与错误页（回显路径/细节）一律 `no-store`；摘要 URL `data/concepts-graph.<前缀 1-64 hex>.json` 命中激活摘要 → 图原字节 + `immutable` 长缓存，形状对但摘要不匹配 → 404（精确寻址，不回退）；通用静态 `no-cache`。
- **selfcheck.mjs 扩至 33 断言**（25–30 为 P7-d 面，含备用镜像夹具：宿主侧 app-root 写 alt 挂载与 ACTIVE）。

## 验收门槛对照（§11.3 P7-d 行）

| 门槛 | 证据 |
| --- | --- |
| 同缓存键不跨用户/跨版本串内容 | selfcheck 26（两用户不同 Cookie、同路径 v1/v2 各归各、正文互斥）；selfcheck 25（个性化页/错误页 no-store 不进共享缓存）；battery T9 |
| 镜像切换后已有实验留在旧版本直到结束 | selfcheck 27 + battery T4：切换后旧会话重放同一步仍产出 main 的 302、`content-digest` 仍 main 摘要（钉定条目，不查当前内容） |
| 切换新版本需显式创建新环境 | selfcheck 27 + battery T5：切换后显式创建的会话才绑定 alt（创建应答摘要 = alt），其步骤 1 产出 alt 的 1502 |
| HTML 与引擎摘要不匹配时拒绝组合 | 启动期容器 open_zioge runtime major.minor 校验（既有）；本服务器面 HTML 与内容源摘要同源绑定（摘要头 + 缓存分区 + 摘要 URL 精确寻址），跨摘要的 HTML 不可被服务；WASM/引擎侧配对（浏览器 build_info() 对比）归站点浏览器面（P7-0），不在本服务器面 |
| 两镜像同时访问与切换（§12 矩阵） | battery：旧会话（main 钉定）与激活挂载（alt）并发服务；ACTIVE 切换 main↔alt↔main 分区共存（T7 回切后摘要头正确——缓存分区未串） |

## 两套证据

1. **selfcheck 33 PASS / 0 SKIP / 0 FAIL**（19–24 为 P7-b 回归；25–30 为 P7-d；源码模式，debug zio-cli 编译当前源）。
2. **镜像模式 curl 电池 9/9**（/tmp/p7d-img/battery.sh）：tools/build-site-zioge.sh 打包 app 镜像（内容与静态资源在容器资源区）+ /tmp 仅镜像/二进制/app-root（含 mounts.json、alt 图、ACTIVE）无 checkout 启动；T1 摘要头/缓存策略、T2 main 运行 302、T3 切 alt（摘要变 + 步骤代码 (* q 500)）、T4 旧会话钉定（302 + main 摘要）、T5 新环境显式绑 alt（1502）、T6 坏 ACTIVE 保持服务、T7 回切 main 分区、T8 摘要 URL immutable/404、T9 /session no-store。

## 已知边界（如实）

1. **挂载集 = 内容挂载**：多镜像在 SSR 内容层（概念图 + 实验基线 + 静态资源）；整个 zioge 容器级（runtime/wasm/engine 摘要配对）切换归部署片（计划 §13）。
2. **"直到结束或到期"**：实验会话结束 = 关闭/删除（DELETE/close）；实验会话本身无 TTL——"到期"语义未实现，如实挂账。
3. **切换是全局的**（激活挂载 per-request 解析、宿主 ACTIVE 文件控制，客户端不可注入路径）；两镜像"同时访问"经钉定会话（旧）+ 激活（新）达成，不是每会话可选镜像。
4. **渲染缓存有界但无逐出策略承诺**（FIFO 上限 64）；命中率无外部可观测面（合同是不串内容，不是性能）。
5. **lang-missing/unknown-concept 等类型化错误页也 no-store**——回显请求细节，保守处理。

## 方言注记（实现期实证，非缺陷）

- `recur` 不得进 `try` 体（非尾位置）——本片新代码两次触发，均改为先捕获成值再续循环（main--load-mount、content--mounts-from）；`catch` 臂同样非尾位置。
- `subs` 仅三参形式；`cond` 子句为列表形（测试需再包一层括号）。
- 修一处 P7-b 遗留结构隐患：experiments--form-run 的 step 缺失分支原为单臂 `if`（bad-request 被构造后丢弃、继续执行）——本片把 `let*` 修成 `if` 的 else 分支。

## 结论

P7-d 完成门槛全过（"到期"语义如实挂账，见边界 2）。P7 四片：P7-0/P7-a/P7-b/P7-d 已验收，**P7-c（OIDC）待真实可达 provider，不能用 mock 冒充**（计划 §14.2）。0.7 候选不推进版本、不打 tag、不发行。
