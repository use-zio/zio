# The Zio product site: static Astro build served by nginx. The build runs
# from the repository-root context so getBuildInfo can read the checkout's
# git metadata (branch/commit render in the footer provenance line).
# CACHEBUST invalidates the COPY layer when dokploy's clone cache misbehaves;
# the git-log line makes the checked-out commit visible in build logs.
FROM oven/bun:1 AS build
WORKDIR /src
ARG CACHEBUST=none
COPY . /src
RUN git log --oneline -1 || true
WORKDIR /src/apps/site
RUN bun install --frozen-lockfile && bun run build

FROM nginx:1.27-alpine
COPY --from=build /src/apps/site/dist /usr/share/nginx/html
EXPOSE 80
