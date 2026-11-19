# §11.3 P7-b 交付验收记录（匿名会话与用户状态）

日期：2026-11-19。分支 `feat/lang-semantics`（L1=27d9486、L2=e100e82、§11.4 P7-a=65ba37a 之后）。覆盖 next-release-zioge-live-site.md §11.3 P7-b 行的完成门槛与 §8.2 用户/会话合同。

## 交付面

- **apps/server/sessions.zio（新）**：会话 id = SHA-256(32 字节随机 ‖ 时钟) 十六进制（不可猜测）；Cookie `p7a_sid`（HttpOnly / SameSite=Lax / Secure / Path=/，Max-Age=空闲 TTL 7 天）；get-or-create（命中续期 / 未命中或过期重建）；TTL 清扫（空闲 ≥ TTL 整体删除——服务端状态删除入口）；进度记录（概念阅读 `sessions--record-concept`、实验执行 `sessions--record-experiment`）；合并语义纯函数 `sessions--merge-progress`（P7-c 登录接线点：概念取最近时间戳、实验运行次数累加、步号与时间取较新）；所有权判定 `sessions--owns?`（按调用者既有 Cookie 判定）。
- **main.zio pump 接线**：请求级 get-or-create → 分发 → 概念页命中记录（200 才记）→ 实验 API 经 `:anon-next` 回写运行进度 → sweep → 新会话注入 Set-Cookie。状态形状 `{experiments, anon}`。
- **所有权绑定**：experiments.zio 两个创建点绑 `:owner`（调用者既有 Cookie 的 sid；无 Cookie API 客户端创建 owner=nil，保持既有 API 兼容）；路由层 `experiments--guarded` 包 9 个会话操作调用点（API 与表单面同合同），跨所有者 → **403 ownership-denied**（errors.zio 类型化）。
- **进度可观测**：GET `/session` 进度页（router.zio + html--progress-page）——只渲染调用者本人记录，会话标识脱敏（前 8 位）；会话页导航加「我的进度」。
- **selfcheck.mjs 扩到 27 断言**（19–24 为 P7-b 面）；HTTP 自检 **27 PASS / 0 SKIP / 0 FAIL**。

## 验收门槛对照（§11.3 P7-b 行）

| 门槛 | 证据 |
| --- | --- |
| 匿名可进入概念 | selfcheck 02/03/14（概念页 200、零 script）；场景 S3 |
| 连续执行、记录进度 | selfcheck 21（概念页命中 + 表单会话跑步骤 → /session 双条目：closures 阅读、multiple-values-returning 已运行 1 步最近步骤 1）；场景 S5/S6 |
| 登录后合并且不重复计数 | 纯函数离线探针 8/8（账号较新胜出、匿名较新胜出、并集、运行 2+3=5 累加、步号/时间取较新、空匿名恒等）——真实登录接线归 P7-c（诚实注记：本片不接登录） |
| 两个用户互不可见（会话与进度均隔离） | selfcheck 22 全矩阵：U2 进度页为空、U2 run/view U1 会话 403 ownership-denied、U1 run 无主 API 会话 403、无 Cookie run 有主会话 403；curl 场景 S7–S12 同矩阵 |
| 会话标识不可预测且不落日志明文 | selfcheck 19（64 位 hex）+ 24（服务器 stdout/stderr 全量收集无 sid）；curl S14 同断言 |
| Cookie 连续性 | selfcheck 20（续访不重发）；curl S2 |
| 未知/过期 sid 重建 | selfcheck 23：未知但格式合法的 sid → 重发全新会话（与 TTL 过期重建同一 create 分支） |

## 离线探针（sessions.zio 纯函数，VM 面直跑）

- merge 8 项（上表）；owns? 矩阵 5/5；Cookie 解析 3（合法/非法 hex/缺省）；命中续期（同 sid、last-seen 刷新、表不长）；sweep（过期丢弃、恰临边界 = 过期、空表）；Set-Cookie 形状；valid-id 正反。
- `/tmp/zio-probes/merge2.zio`、`merge3.zio`、`merge4.zio`、`merge5.zio`。

## curl 场景电池（/tmp/p7b-run/scenarios.sh，14/14 PASS）

S1 发放 64 位 hex；S2 续访不重发；S3 概念页；S4 表单创建 303；S5 真实 runner 步骤（Completed + 302）；S6 /session 双进度条目；S7 U2 空进度；S8/S9 跨所有者 run/view 403；S10 无 Cookie API 创建并运行（owner=nil 兼容）；S11 Cookie 调用者 run 无主会话 403；S12 无 Cookie run 有主会话 403；S13 未知合法 sid 重发；S14 sid 不落日志。实跑对象：tools/build-site-zioge.sh 打包的 /tmp/p7b-site.zioge（app 镜像，无 checkout 启动），runner 子进程交付。

## 已知边界（如实）

1. **合并未接线**：`sessions--merge-progress` 为纯函数（P7-c 登录接线点），本片离线验证；登录态不存在，故「登录后合并」端到端归 P7-c。
2. **7 天 TTL 不实跑**：真过期等待不可行；过期重建分支经「未知合法 sid → 重发」实证（同一 create 分支），TTL 比较与清扫经离线探针实证。
3. **无 Cookie 客户端会话即抛**：每请求新建（无 Cookie 无从续期），进度对这类调用者不可持续——设计使然（API 兼容优先）。
4. **进度页时间戳为 ms 原值**：无时间格式化 native，如实显示。
5. **SameSite=Lax 非 Strict**：顶层导航跨站仍带 Cookie，站内表单 POST 不受影响；CSRF 深度防御（Origin 校验）归 P7-c/部署面。

## 结论

P7-b 完成门槛全过（合并为纯函数交付并测试，接线归 P7-c）；不推进候选版本、不打 tag、不发行。
