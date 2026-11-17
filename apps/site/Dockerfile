# The Zio product site: static Astro build served by nginx. The build runs
# from the repository-root context so getBuildInfo can read the checkout's
# git metadata (branch/commit render in the footer provenance line).
# CACHEBUST invalidates the COPY layer when dokploy's clone cache misbehaves;
# the git-log line makes the checked-out commit visible in build logs.
FROM oven/bun:1 AS build
WORKDIR /src
ARG CACHEBUST=none
# 构建身份：发布/预览管线可以用 --build-arg ZIO_BUILD_TIME=<ISO-8601 UTC>
# 注入确定的构建时间（页脚「构建：」那一行读它）。不注入时，站点按契约
# 依次尝试 SOURCE_DATE_EPOCH、提交自身时间、墙钟 —— 镜像上下文里没有 .git
# （.dockerignore 排除了它），所以注入是这条路径上唯一稳定的来源。
ARG ZIO_BUILD_TIME=
ENV ZIO_BUILD_TIME=${ZIO_BUILD_TIME}
COPY . /src
RUN git log --oneline -1 || true
WORKDIR /src/apps/site
RUN bun install --frozen-lockfile && bun run build

FROM nginx:1.27-alpine
COPY --from=build /src/apps/site/dist /usr/share/nginx/html
EXPOSE 80
