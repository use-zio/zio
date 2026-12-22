# The SSR site image (S2): a zioge app container served by the zio runtime,
# replacing the static Astro/nginx pipeline (apps/site/docker-compose.dokploy.yml).
# Four stages:
#   1. runtime   — zio + zio-experiment-runner from a clean checkout
#   2. assets    — dist-zio content/asset build (bun)
#   3. pack      — apps/server source + dist-zio → /opt/site.zioge
#   4. serve     — runtime + packed container, listens on :80
#
# The packed container carries every content JSON and static asset in its
# resource region (apps/site/scripts/build-site-zioge.sh), so serving needs
# no web-root and no checkout: statics--serve reads the resource region first.
FROM rust:1-slim AS runtime-build
# zio-js binds QuickJS through rquickjs with the `bindgen` feature, so
# libclang is a build dependency of zio, not an optional tool.
RUN apt-get update \
 && apt-get install -y --no-install-recommends clang libclang-dev \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY langs langs
COPY toolchain toolchain
COPY contribs contribs
COPY libs libs
COPY examples examples
RUN cargo build --release -p zio-lang -p zio-host

# ── wasm: browser engine built from langs/core ─────────────────────
# The bundle is a compiler output, not a source file; the site image builds
# it here instead of reading a committed copy.
FROM rust:1-slim AS wasm-build
RUN apt-get update \
 && apt-get install -y --no-install-recommends git \
 && rm -rf /var/lib/apt/lists/* \
 && rustup target add wasm32-unknown-unknown \
 && cargo install wasm-bindgen-cli --version 0.2.126 --locked
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY langs langs
COPY toolchain toolchain
COPY contribs contribs
COPY libs libs
COPY examples examples
COPY apps/site/scripts/build-wasm.sh apps/site/scripts/build-wasm.sh
# Provenance: the .git directory travels with the context (ADR-049), so the
# engine stamp names the same commit as the site build-info below.
COPY .git .git
RUN mkdir -p apps/site/public/wasm && bash apps/site/scripts/build-wasm.sh

# ── dist-zio: content graphs + bundled client assets ────────────────
FROM oven/bun:1 AS assets-build
# bun:1 is debian-slim: no git. Install it once, before anything that busts
# with source changes, so the layer caches across deploys.
RUN apt-get update \
 && apt-get install -y --no-install-recommends git \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /build/apps/site
COPY apps/site/package.json apps/site/bun.lock ./
RUN bun install --frozen-lockfile
COPY apps/site ./
COPY --from=wasm-build /src/apps/site/public/wasm /build/apps/site/public/wasm
# build-site-graph.mjs reads the org corpus from apps/site/content/ (already
# inside the COPY above) plus the reference sources: lib .zio sources, the
# embedded stdlib assets and the repo's own zio tooling.
COPY libs /build/libs
COPY langs/core/assets/std /build/langs/core/assets/std
COPY tools/zio /build/tools/zio
COPY Cargo.toml /build/Cargo.toml
# Provenance (ADR-049): the .git directory travels with the build context so
# the stamp reflects the real checkout — commit, ref, dirty, build time.
# The Dokploy checkout is clean, but /build only holds a partial COPY —
# without `git reset --hard` the missing paths would read as deletions and
# fabricate dirty=true. Resetting restores the full HEAD tree (no network).
ARG ZIO_BUILD_COMMIT
ARG ZIO_BUILD_BRANCH
ARG ZIO_BUILD_REF
ARG ZIO_BUILD_TAG
ARG ZIO_BUILD_DIRTY
ARG ZIO_BUILD_TIME
ENV ZIO_BUILD_COMMIT=$ZIO_BUILD_COMMIT \
    ZIO_BUILD_BRANCH=$ZIO_BUILD_BRANCH \
    ZIO_BUILD_REF=$ZIO_BUILD_REF \
    ZIO_BUILD_TAG=$ZIO_BUILD_TAG \
    ZIO_BUILD_DIRTY=$ZIO_BUILD_DIRTY \
    ZIO_BUILD_TIME=$ZIO_BUILD_TIME
COPY .git /build/.git
# Provenance repair is only valid on a real work-tree. A submodule checkout
# copies a .git *pointer file* (gitdir: ../.git/modules/zio) whose target is
# absent in the context, so git cannot resolve a repository at all; and when
# the build passes ZIO_BUILD_DIRTY explicitly, the working tree state is the
# fact being recorded — reset would overwrite uncommitted changes back to
# HEAD and falsify the stamp. In both cases keep the context as-is and let
# build-info fall back to the injected env values.
RUN if [ -f /build/.git ] && grep -q '^gitdir:' /build/.git; then \
      echo "build-info: skipping git reset (submodule pointer .git)"; \
    elif [ -n "${ZIO_BUILD_DIRTY}" ]; then \
      echo "build-info: skipping git reset (explicit ZIO_BUILD_DIRTY, keep work tree)"; \
    else \
      git config --system --add safe.directory /build \
      && git -C /build reset --hard HEAD; \
    fi
# Content graphs (checked-in snapshots are refreshed from the real sources)
# then the asset bundle. No Astro, no pagefind: the SSR site serves pages
# from apps/server Zio and statics from dist-zio itself.
RUN bun scripts/build-map-graph.mjs \
 && bun scripts/build-concepts-graph.mjs \
 && bun scripts/build-site-graph.mjs \
 && bun scripts/build-star-graph.mjs \
 && bun scripts/build-assets.mjs

# ── pack: SSR sources + dist-zio → /opt/site.zioge ──────────────────
FROM debian:trixie-slim AS pack
COPY --from=runtime-build /src/target/release/zio /usr/local/bin/zio
# ZIO_CLI: the pack script derives a repo-root zio path that doesn't
# exist inside this stage — point it at the copied runtime instead.
ENV ZIO_CLI=/usr/local/bin/zio
WORKDIR /pack
COPY apps/site/server ./apps/site/server
# The script resolves its repo root from its own location (<root>/apps/site/scripts/),
# so keep that layout: root=/pack, apps/site/server beside it.
COPY apps/site/scripts/build-site-zioge.sh /pack/apps/site/scripts/build-site-zioge.sh
COPY --from=assets-build /build/apps/site/dist-zio /pack/dist-zio
RUN chmod +x /pack/apps/site/scripts/build-site-zioge.sh && /pack/apps/site/scripts/build-site-zioge.sh \
      --site-dist /pack/dist-zio -o /opt/site.zioge

# ── serve: runtime + packed site container ──────────────────────────
FROM debian:trixie-slim
# Same Debian release as the rust builder: the binary links the builder's
# glibc and an older runtime rejects the versioned symbols.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY --from=runtime-build /src/target/release/zio /usr/local/bin/zio
# Experiments run in a child process; the runner must sit beside the runtime
# (contribs/native/host/src/experiments.rs resolves it by adjacency).
COPY --from=runtime-build /src/target/release/zio-experiment-runner /usr/local/bin/zio-experiment-runner
COPY --from=pack /opt/site.zioge /opt/site.zioge
# Session/anonymous state and experiment app-roots live here.
RUN mkdir -p /run/app-root
EXPOSE 80
# --app-web-root is deliberately absent: the packed container serves both
# content and statics from its resource region (§11.4-1, no checkout).
ENTRYPOINT ["zio", "--app", "/opt/site.zioge", "--app-bind", "0.0.0.0:80", "--app-root", "/run/app-root"]
