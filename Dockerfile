# ── build the Astro site ────────────────────────────────────────
# The site is static: Astro emits apps/site/dist, served by nginx.
# `public/wasm` is copied verbatim, so tools/build-wasm.sh must run before this
# image is built — a stale wasm means the page runs an old engine.
FROM oven/bun:1 AS site-build
WORKDIR /build/apps/site
COPY apps/site/package.json apps/site/bun.lock ./
RUN bun install --frozen-lockfile
COPY apps/site ./
# The whole docs/ tree is the site corpus: docs/design, docs/manual and
# docs/blog are loaded as the /docs, /book and /blog collections.
COPY docs /build/docs
COPY plan /build/plan
# The /reference/ pages are extracted from libs/**.zio `;; doc:` comments at
# build time (apps/site/src/lib/zio-lib-docs.mjs), so the sources must exist.
COPY libs /build/libs
# The same loader also reads the embedded stdlib source, whose canonical
# home is the zio-core crate's assets. Searching it is how the /reference/
# pages for std/ exist at all.
COPY langs/core/assets/std /build/langs/core/assets/std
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
RUN bun run build

# ── serve ───────────────────────────────────────────────────────
FROM nginx:alpine
COPY nginx.conf /etc/nginx/conf.d/default.conf
COPY --from=site-build /build/apps/site/dist /usr/share/nginx/html
# Raw corpus sources: docs/ recursively (design/, manual/, blog/) and plan/.
COPY docs /usr/share/nginx/html/docs
COPY examples /usr/share/nginx/html/examples
COPY plan /usr/share/nginx/html/plan
