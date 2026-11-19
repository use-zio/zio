# ── build the Astro site ────────────────────────────────────────
# The site is static: Astro emits apps/site/dist, served by nginx.
# `public/wasm` is copied verbatim, so tools/build-wasm.sh must run before this
# image is built — a stale wasm means the page runs an old engine.
FROM oven/bun:1 AS site-build
WORKDIR /build/apps/site
COPY apps/site/package.json apps/site/bun.lock ./
RUN bun install --frozen-lockfile
COPY apps/site ./
# The /reference/ pages are extracted from libs/**.zio `;; doc:` comments at
# build time (apps/site/src/lib/zio-lib-docs.mjs), so the sources must exist.
# The docs/ corpus (design/book/blog/plan) is internal and is NOT part of the
# site build; it ships only inside the zio release archives.
COPY libs /build/libs
# The same loader also reads the embedded stdlib source, whose canonical
# home is the zio-core crate's assets. Searching it is how the /reference/
# pages for std/ exist at all.
COPY langs/core/assets/std /build/langs/core/assets/std
# The tools collection extracts the same doc comments from the repo's own zio
# tooling — the scripts ARE documentation (content.config.ts). Without it a
# clean git build dies on ENOENT scanning tools/zio/.
COPY tools/zio /build/tools/zio
COPY Cargo.toml /build/Cargo.toml
# Git is not copied into this build. CI may supply verified provenance.
ARG ZIO_BUILD_COMMIT
ARG ZIO_BUILD_BRANCH
ARG ZIO_BUILD_TAG
ARG ZIO_BUILD_DIRTY
ENV ZIO_BUILD_COMMIT=$ZIO_BUILD_COMMIT \
    ZIO_BUILD_BRANCH=$ZIO_BUILD_BRANCH \
    ZIO_BUILD_TAG=$ZIO_BUILD_TAG \
    ZIO_BUILD_DIRTY=$ZIO_BUILD_DIRTY
# wasm/ is committed under apps/site/public and rebuilt with tools/build-wasm.sh.
# `build:bun` — not `build` — because bun run aliases `node` to itself, and the
# node:test-based step dies outside a real test runner (实测 2026-11-20:
# "Cannot use test.skip outside of the test runner"). build:bun 用 bun test 跑
# 同一个测试文件，步骤与 build 一一对应。
RUN bun run build:bun

# ── serve ───────────────────────────────────────────────────────
FROM nginx:alpine
COPY nginx.conf /etc/nginx/conf.d/default.conf
COPY --from=site-build /build/apps/site/dist /usr/share/nginx/html
# Only the built site is served. Raw corpus sources (docs/, examples/) are
# not published here; they travel inside the zio release archives instead.
