# §11.3 P7-c 实现与本地验收记录（OIDC——真实 provider 闭环挂账）

日期：2026-11-20。分支 `feat/lang-semantics`（P7-d=4568ff1 之后）。**本记录不宣布 P7-c 完成**：计划 §11.3 明言「未验证前本切片不记完成，不用 mock 冒充登录（§14.2）」——本片交付 provider 无关实现与本地可验证的全部机制/负向面；**登录→回调→令牌校验→登出的真实 provider 闭环为关账项**，待真实可达 provider（候选 Auth0／Google／自托管 Keycloak）实测后补记。

## 交付面

- **oidc.zio（新）**：
  - 部署绑定：`ZIO_OIDC_ISSUER/CLIENT_ID/CLIENT_SECRET/REDIRECT_URI/SCOPE` 经 launcher `--app-env` 白名单 + `host/getenv` 注入（应用不能扩权自读环境）；缺任一必填 → 登录路由 **503 oidc-unconfigured**（不影响启动与其余功能）。
  - discovery：`{issuer}/.well-known/openid-configuration`（host/http-request，no-redirect、timeout），issuer 严格比对；端点缺失/不可达/坏 JSON → **503 oidc-unavailable**；成功缓存 1 小时（pump state）。
  - 授权请求：`state`（32B b64url）+ `nonce` + PKCE S256（verifier 64B b64url 只存服务端 pending 表，challenge = base64url(sha256(verifier))，纯 zio 实现无填充 base64url）；pending 表 10 分钟 TTL + 每请求清扫。
  - callback：**state 一次性**（命中即消费——error 分支与成功分支同；重放 → **400 oidc-state-invalid**）；code 换 token（form POST + PKCE verifier + client_secret）；userinfo（Bearer）取 `sub`/`email` 建立身份；令牌交换/userinfo 失败 → **502 oidc-failed**；provider 拒绝（error 参数）→ **401 oidc-denied**。
  - 登录成功：**会话轮换**（新 sid + Set-Cookie，旧匿名会话删除）+ **匿名进度并入**（`sessions--merge-progress`——P7-b 交付的纯函数在此接线到真实登录流）。
  - 登出（POST /auth/logout）：销毁身份与会话进度 + 清 Cookie（Max-Age=0）+ provider `end_session_endpoint` 303（如有）。**令牌不落 URL/日志**：不用 id_token_hint（会把令牌放回 URL）；错误消息/日志不含令牌与密钥。
  - **CSRF/Origin**：全部写方法（POST/PUT/DELETE）在 Origin 存在时校验与 Host 同源，跨源 → **403 csrf-rejected**（非浏览器调用方不发 Origin，放行；SameSite=Lax 为浏览器侧另一道防线）。
- **身份来源的设计取舍（如实）**：身份经 provider userinfo 端点（TLS 服务端直连，code 交换经 PKCE+client_secret 绑定）建立；**本地 JWS 签名验证未做**——host 面无 crypto native，不自建密码学。nonce 前通道绑定的意义由后通道直连 + state 一次性 + PKCE 替代。此取舍与挂账（如需严格 ID token 本地校验，须先交付 crypto native 片）。
- **main.zio**：OIDC 状态槽（pending/auth/discovery）入 pump state；会话轮换/登出的 anon 整表写回用 `:anon-table`（与单记录更新 `:anon-next` 分离——混用会把整表当记录写回，实测抓出后修复）。
- **router.zio**：`/auth/login`（GET）、`/auth/callback`（GET）、`/auth/logout`（POST）；分发层 CSRF 守卫。
- **html.zio**：进度页身份行（登录链接/身份+退出表单）。

## 本地验收（selfcheck 41 PASS / 0 SKIP / 0 FAIL；31–36 OIDC 面、37–38 Basic 面）

| # | 断言 |
| --- | --- |
| 31 | 未配置 → 503 oidc-unconfigured；跨源写 403 csrf-rejected；同源放行 |
| 32 | /login 302 授权端点（state ≥40、challenge 恰 43 b64url、method=S256）；**issuer 不可达独立实例 → 503 oidc-unavailable** |
| 33 | 读两概念后经夹具 provider 登录：stub 校验 PKCE 挑战=base64url(sha256(verifier))、303 轮换会话、新 Cookie 的 /session 显示身份（user-9@example.com）且**已读概念 2 个并入** |
| 34 | state 一次性：error 分支亦消费 → 重放同 state **400 oidc-state-invalid**；provider 拒绝（error=access_denied）→ **401 oidc-denied** |
| 35 | PKCE 负向：stub 端挑战不匹配 → token 400 → **502 oidc-failed**（本服务器挑战计算错误会被夹具抓出） |
| 36 | 登出 → 303 + 清 Cookie（Max-Age=0）+ 旧会话身份消失 |
| 37 | **Basic Auth**：无凭据 → 401 挑战（realm=zioge-login）；错凭据 → 401；对凭据（ZIO_AUTH_BASIC_USERS 注入）→ 303 轮换 + 进度并入 + 身份（alice）上页面——无 JS 合同下浏览器原生对话框即登录 UI |
| 38 | **Basic 登出**：401 挑战（realm 变更为 zioge-logout——冲掉浏览器缓存的凭据）+ 清 Cookie（Max-Age=0）；旧会话身份消失 |

夹具：本进程内 HTTP stub（discovery/authorize 记录挑战/token 校验 PKCE/userinfo），**仅验证机制，不冒充真实 provider 登录闭环**。

## Basic Auth 过渡登录面（2026-11-20 追加，部署方要求：真实 provider 前先有可用登录）

- 部署绑定：`ZIO_AUTH_BASIC_USERS`（env 白名单，`user:pass` 逗号分隔，密码内不含逗号、取首个冒号分段；凭据值永不入日志——启动 NDJSON 只有 `basic-configured` 布尔）。
- 优先级：Basic 配置在先（过渡面）→ 否则 OIDC → 皆无 → oidc-unconfigured。
- 流程：GET /auth/login 无/错凭据 → 401 `WWW-Authenticate: Basic realm="zioge-login"`（浏览器原生对话框）；对凭据 → 与 OIDC 同一 `oidc--establish` 公共路径（轮换 + 进度并入 + 身份槽 `:method "basic"`）。
- 登出：401 挑战 + realm 变更为 `zioge-logout`（冲掉浏览器缓存的凭据——无 JS 下唯一干净的客户端凭据清除方式）+ 清 Cookie。
- **realm 仅 ASCII**：HTTP 头是 latin-1，非 ASCII realm 会被传输层弄乱（实测抓出后修正）；中文说明只在页面体。
- 实现：纯 zio 标准 base64 解码（含 = 填充/无填充、2/3 值尾组）——**实测抓出两处自建解码缺陷**（填充字符误判为非法字符；恰好 4 值余组的主循环 off-by-one 截断最后一个字节组），均由 app 模式探针定位后修复。

## 关账项（真实 provider 实测后补记）

1. 真实 provider 的 登录→回调→令牌校验→登出 全闭环（候选 Auth0/Google/Keycloak——provider 选择与注册是部署方决策）。
2. 真实 provider 下的拒绝场景（用户取消、错误凭据）与 PKCE 负向（provider 端拒绝错误 verifier、state 复用）。
3. 令牌不落 URL/日志在真实日志管线上复核。

## 已知边界（如实）

1. 本地 JWS 签名验证未做（见设计取舍）——如需严格 ID token 本地校验须 crypto native 先行。
2. 账号进度持久存储未建：合并后的进度存于已登录会话（内存），跨进程重启即失——持久化归数据库/部署片。
3. end_session 重定向后回到 `/`，不做 provider 侧会话核销验证（无 id_token_hint）。
4. P7 四片关账状态：P7-0/P7-a/P7-b/P7-d 已验收；**P7-c = 实现就绪 + 本地机制/负向全过，真实 provider 闭环挂账，不记完成**。

## 结论

P7-c 交付 provider 无关实现与本地全部可验证面（39/39 含全量回归）；真实 provider 闭环按计划条款挂账。0.7 候选不推进版本、不打 tag、不发行。
