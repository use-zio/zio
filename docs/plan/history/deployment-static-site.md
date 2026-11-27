# 部署与环境契约

本文记录部署契约：每个环境一个 Dokploy Compose 栈、一个 `site` 服务
（`Dockerfile`：bun 构建 Astro 静态站点 → nginx 托管）。
Groiz 是独立项目（[use-zio/groiz](https://github.com/use-zio/groiz)），不在本仓库，
其运行与部署不在此栈内。

## 环境

| 环境 | Dokploy 栈 | 域名 | 分支 |
| --- | --- | --- | --- |
| 生产 | `zio` | zio.lszio.space | `main` |
| PR 预览 | 预览项目 | `zio-pr-<n>.<PREVIEW_ZONE>` | PR（`pull_request_target`，限同仓库 OWNER/MEMBER/COLLABORATOR 或 `workflow_dispatch`） |

自 0.5.0 起仓库收敛为 main-only（dev 分支退役，发布走 `v*` 标签）；
原 `zio-dev` 开发栈（跟踪 dev）随之失去跟踪目标，应在 Dokploy UI 删除。

两个常驻栈与 PR 预览都部署同一个 `docker-compose.dokploy.yml`。

## 什么跑在哪里

- `site`：nginx 托管 Astro 静态站点与 WASM 引擎，暴露 80。

栈内只 `expose`，不发布宿主端口——宿主端口是全局资源而 Dokploy 项目不是，
多个栈共享同一主机；本地端到端验证用 `docker-compose.local.yml` 覆盖把 80
映射到 `127.0.0.1:18080`：

```bash
docker compose -f docker-compose.dokploy.yml -f docker-compose.local.yml up
```

Dokploy 侧走内部网络按域名路由。

## 部署与域名绑定

1. Dokploy 的 `zio` 栈指向 `main` 的 `docker-compose.dokploy.yml`。
2. 两个域名的上游都必须为服务 `site`、端口 `80`。2026-10-17 已完成旧服务名 `zio` → `site` 的绑定迁移；旧绑定会让 Dokploy 在构建前报 `service "zio" does not exist in the compose`，即使旧容器仍在运行。
3. 部署后验证：`curl -fsS -o /dev/null -w '%{http_code}\n' https://zio.lszio.space/` 返回 `200`；首页页脚 build-provenance 戳显示新构建时间（P7-0 产物自证；compose 未传 build args 时分支/commit 显示"信息不可用"占位，见 ADR-049）；`curl -fsS https://zio.lszio.space/data/concepts-graph.json` 返回内容图谱。开发域名同样验证，并在浏览器运行 REPL；CI 通过或部署入队不代表线上已更新。（旧验证行的 `/examples/manifest.tsv` 已不成立：Astro 站点从不托管 examples/，2026-11-20 核实 dist 无此路径。）

## 静态资源与 WASM

- 站点是纯 Astro 静态产物：`Dockerfile` 用 `bun run build:bun` 构建 `apps/site`
  （`bun run` 会把脚本里的 `node` 别名成自身，node:test 步骤在非 test 模式下
  必挂，所以容器内测试走 `bun test`——2026-11-20 部署失败实测），nginx 只托管
  `dist`。`docs/`、`book/`、`blog/`、`examples/` 不上站点，随 zio 发布档案分发。
- `apps/site/public/wasm/` 是提交的 WASM 产物。改过 `langs/core/src/` 或
  `langs/core/assets/std/core.zio` 后必须先跑 `./tools/build-wasm.sh` 再重建镜像，
  否则页面会静默运行旧引擎。
- nginx 缓存策略：`/_astro/` 哈希资产 `immutable`；`/wasm/` 为
  `max-age=0, must-revalidate`，确保引擎随构建更新。

## 备份与恢复

`site` 是无状态静态栈，没有需要备份的持久卷。回滚靠重新部署指定的
镜像/commit；Dokploy 栈本身的配置（域名上游、预览用 secrets/vars）按下列
运维清单维护。

### 公网入口排障

公网入口经过 `aliyun` 上的 FRPS，转发至 `labray` 的 Traefik，再按域名进入 `site`。公网边缘主机不是应用部署主机；不要因边缘 Docker 中没有容器就重新初始化部署。

- FRP：`web` / `websecure` / `dokploy` 必须由实际部署主机注册，不能由 Mac 等客户端的同名代理抢占后转发到空的本机端口。部署主机启动时网络可能尚未就绪，客户端必须能重试初次连接失败。
- Traefik：`/etc/traefik/traefik.yml` 是静态配置；`http.middlewares` / `http.routers` 等属于动态配置目录。写错位置会使入口容器持续重启；修复前备份配置，保留已有路由、认证中间件与 ACME 证书存储。
- 应用：入口恢复后再核对域名上游与部署日志。Zio 是无状态站点，无需清理数据卷、重建 Swarm 或重启其他应用。


## CI 与预览

- `.github/workflows/ci.yml`：push 覆盖 `main`；jobs 为 `build and test`
  （含自举契约、fmt 与 clippy）、`wasm build`、`library contracts`、`language server`。
- `.github/workflows/preview.yml` + `tools/preview-stack.sh`：PR 预览，走 Dokploy API。已验证的端点：`compose.one/create/update/saveEnvironment/deploy/delete`、`domain.byComposeId/create/delete`（`deleteByComposeId` 不存在）。必需 secrets/vars：`DOKPLOY_PROJECT_ID`、`DOKPLOY_ENVIRONMENT_ID`、`DOKPLOY_GITHUB_ID`、`DOKPLOY_API_TOKEN`；vars：`DOKPLOY_API_URL`（裸主机名，不带 `/api` 后缀）、`PREVIEW_ZONE`。删除预览会同时删除域名与 compose。
- `.github/workflows/deploy.yml` + `tools/deploy-stack.sh`：workflow_dispatch 手动重部署生产/开发栈（`project.all` 按名称解析 compose → `compose.update` 钉分支 → `compose.deploy`）。注意 tRPC 形状：GET 的 `?input=` 与 POST body 同样要包 `{"json":...}`，不包则 400 `expected object, received undefined`（2026-11-20 实测）。生产栈 autoDeploy 开启时，push `main` 即自动重建，无需手动触发。

## 手动运维清单（未自动化）

- [ ] GitHub 分支保护：`main` 设必需检查——需在 GitHub 仓库设置手动配置。
- [ ] 删除 Dokploy `zio-dev` 栈与 zio-dev.lszio.space 域名上游（dev 分支已退役）。
- [x] Dokploy 域名上游：`zio` 与 `zio-dev` 两个栈均绑定 `site:80`（2026-10-17）。
- [ ] 预览所需 `DOKPLOY_*` secrets/vars 与 `PREVIEW_ZONE` 在 GitHub 仓库配置。
