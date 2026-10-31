# The loom web-console image: zio-cli built from a clean checkout with
# the same recipe as /Dockerfile.zio, plus the apps/loom app tree. The
# entrypoint writes the provider config from env (the API key value is
# never in the image — provider.json only names the env var) and serves
# the web surface on 0.0.0.0:7512 behind the platform's reverse proxy.
FROM rust:1-slim AS build
# zio-js binds QuickJS through rquickjs with the `bindgen` feature, so
# libclang is a build dependency of zio-cli, not an optional tool.
RUN apt-get update \
 && apt-get install -y --no-install-recommends clang libclang-dev \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY langs langs
COPY contribs contribs
COPY libs libs
COPY examples examples
COPY apps/loom apps/loom
RUN cargo build --release -p zio-cli

FROM debian:trixie-slim
# Same Debian release as the rust builder above: the binary links the
# builder's glibc and an older runtime rejects the versioned symbols.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates python3 \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/zio-cli /usr/local/bin/zio
# The app's requires resolve under the launcher-granted root (/opt/zio,
# the launcher's ../..), so the libs tree ships beside apps/loom.
COPY apps/loom /opt/zio/apps/loom
COPY libs /opt/zio/libs
# The image IS the launcher here: it grants the public-bind escape and
# the teaching trace (the web console's function-execution panel polls
# it), and points the launcher at the shipped binary and data root.
ENV ZIO_BIN=/usr/local/bin/zio \
    LOOM_ROOT=/data \
    LOOM_APP_ENV="LOOM_PUBLIC_BIND LOOM_TEACH_MODULES" \
    LOOM_PUBLIC_BIND=1 \
    LOOM_TEACH_MODULES=agent
EXPOSE 7512
RUN chmod +x /opt/zio/apps/loom/docker/entrypoint.sh
ENTRYPOINT ["/opt/zio/apps/loom/docker/entrypoint.sh"]
