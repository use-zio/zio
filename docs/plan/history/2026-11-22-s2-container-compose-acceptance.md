# S2 容器与 compose 切换验收

日期：2026-11-22。分支 `feat/site-container`（main e74ac52 之后，0.6.4）。覆盖 next-release-zioge-live-site.md §13-4（修改站点 Dockerfile 与 compose：Zio 负责 SSR 应用）的容器化切片；nginx 完全退役与 P10 收官项不在本记录。

## 交付

| 件 | 内容 |
| --- | --- |
| `Dockerfile.zio-site`（新） | 四阶段：rust:1-slim 构建 `zio-cli`+`zio-experiment-runner` → oven/bun:1 构建内容图与 dist-zio（`.git` 进上下文 + `git reset --hard`，ADR-049 git 字段；空 ARG 不遮蔽 git 回退沿用 0.6.1 修复）→ trixie-slim 打包 app-kind zioge → trixie-slim 运行时服容器。EXPOSE 80，ENTRYPOINT `zio --app /opt/site.zioge --app-bind 0.0.0.0:80 --app-root /run/app-root`——**无 `--app-web-root`**：内容与静态全部出自容器资源区（§11.4-1 无 checkout） |
| `tools/build-site-zioge.sh`（升级） | P7-a 最小版（一个 concepts-graph + 假 styles.css）→ 全量站点打包：dist-zio 154 文件逐个 `--resource` 进容器资源区（`data/` 内容 JSON × 7、`_assets/` JS+CSS、`wasm/`、favicon/brand）；关键文件缺失 fail-closed（site-content/star-graph/symbols/concepts-graph/site-build-info/wasm）；`ZIO_CLI` 环境变量覆盖 runtime 路径（容器 pack 阶段无 target/release） |
| `docker-compose.dokploy.yml` | site 服务 dockerfile `Dockerfile` → `Dockerfile.zio-site`。旧 Astro/nginx 管线（根 `Dockerfile`）保留作为回退路径（§13-8），Astro 退役（§13-10）不在本片 |

资源区合同实证：`langs/core/src/archive.rs` 名称规则（NFC、`/` 分隔、拒绝绝对/点段/保留前缀 `snapshot/`+`hooks/`）对 `data/`、`_assets/`、`wasm/`、`brand/` 全放行；总限 1GB（dist-zio 9.5MB）。

## 本机 .zioge 探针（2026-11-22）

`./tools/build-site-zioge.sh -o /tmp/s2-site.zioge`（154 资源，3.0MB）→ `ZIO_APP_ENTRY=main zio-cli --app /tmp/s2-site.zioge --app-bind 127.0.0.1:8211 --app-root /tmp/app-root`：

- 启动日志：`content-path: image:data/concepts-graph.json`、`web-root: ""`（资源区挂载 ✓）
- `GET /` → 200，`<title>Zio — 星图`，`starCanvas` ✓（星空首页，非旧 302）
- `/welcome/`、`/intro/`、`/reference/functions/` → 200
- `/v/v1/zh/concepts/closures/` → 200 且 `star-shell` 三栏壳 ✓，右栏邻接 `data-star-id` 完整（concepts/experiment/function…）
- `/v/v1/zh/experiments/closure-sharing-isolation/`、`multiple-values-returning/` → 200
- 静态：`/_assets/global.css`（text/css）、`/_assets/star.css`、`/_assets/site-entry.js`、`/wasm/zio_core.wasm`（application/wasm）、`/favicon.svg` 全 200；`/data/star-graph.json` 88 节点/89 边；`/_assets/nope.js` → 404
- 页脚戳：`v0.6.3 · 开发版 · commit e74ac52f`（本机探针时点=0.6.4 分支基于 e74ac52；容器构建后随构建点走）

## 容器全链探针（干净 git clone 构建，模拟 Dokploy 环境）

本机 worktree 是父仓 submodule 的 worktree——`.git` 是指针文件而非仓库目录，`COPY .git` 拷不出真仓库；GitHub clone（Dokploy 构建环境）无此问题。构建用本地干净 clone 对齐环境：

- 构建失败两次、均修在交付里：①zio-proc E0308（上节缺陷 2）；②pack 阶段 `root` 推导——脚本从自身位置（`<root>/tools/`）推 repo root，单文件拷到 `/pack/` 让 root 退化为 `/`；放进 `/pack/tools/` 保持布局。
- `docker build -f Dockerfile.zio-site -t zio-site-zio:0.6.4 .` exit 0；assets-build 层 git 字段真实（`0.6.4 · 4ad33bd5… · feat/site-container`）；pack 层 `127 dist files → /opt/site.zioge 3.0MB`。
- `docker run -p 8222:80` 探针：启动日志 `content-path: image:data/concepts-graph.json`、`web-root: ""`；星空首页（title + `starCanvas`）、`/welcome/` `/intro/` `/reference/functions/`、概念页（`star-shell` 三栏壳）、实验页全 200；`/_assets/global.css`、`/wasm/zio_core.wasm`、`/data/star-graph.json` 全 200；页脚 **`v0.6.4 · 开发版 · commit 92dc0c64`**——构建点（92dc0c6=pack 布局笔）真实携带。

## 版本纪律

0.6.3→0.6.4（六同步位 + Cargo.lock）+ wasm/npm 身份重建。顺手修两个真实缺陷：

1. `BUILD_WRITTEN_FILES` 增加 `apps/site/public/wasm/zio_core.wasm`（npm 侧与站点侧同一条规则）——此前 wasm 构建后被身份脚本计为未提交修改，身份重建流程必然 dirty。
2. **zio-proc rlimit 类型平台缺口**（4ad33bd）：`set_rlimit` 闭包参数硬编码 `i32`——macOS（`__rlimit_resource_t = i32`）编译过、Linux glibc（u32 别名）E0308 编译挂。`Dockerfile.zio-site` 首次真实 Linux 构建抓到；此前 Linux 面从未被镜像构建覆盖过。修法：参数收 `c_int`、调用点统一 `as libc::c_int`（RLIMIT_* 常量个位数值 cast 无损）、glibc 分支内部 cast 回 u32 别名、musl 分支保持 c_int。zio-proc bounded 15 测试 macOS 全绿，Linux 面由本镜像构建验证。

## 部署拓扑实证（Dokploy）

两个 compose 并存且同域不同源：

| composeId | 域名 | 用途 |
| --- | --- | --- |
| `m0PE5I6AP3BuG_ItUXCrh` | zio.lszio.space | 官方（2026-09-30 建） |
| `5Ppfot9r8jXCX-uO2MCnD` | zio-dev.lszio.space | 预览（2026-10-04 建） |

两者 sourceType=github、autoDeploy=true、composePath=`docker-compose.dokploy.yml`——推 main 即自动重建两个域。API 形状：`GET /api/trpc/<proc>?input={"json":{…}}`（POST 用于 mutation，query procedure 不受 POST）。切 compose 文件前的线上实证（2026-11-22）：两域页脚均 `v0.6.3 · commit e74ac52f`，title 仍旧 Astro（管线未切）。
