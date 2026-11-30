# Releasing Zio

The workspace and npm manifests identify this checkout as **0.7.4**. The newest local tag at the start of the architecture reset was `v0.5.0`. Version 0.7.4 is **unreleased** in this checkout. See the [implementation baseline](implementation-baseline.md) for completed checks and the [historical release notes](history/release-before-architecture-reset.md) for prior builds and publication records.

## Pre-release checks

Run from the repository root.

```bash
export RUST_MIN_STACK=134217728
cargo test --locked --workspace --all-features --exclude zio-lang
cargo test --locked -p zio-lang
bash tools/project-status.sh --check
cargo build --locked -p zio-lsp
python3 tools/lsp_probe.py target/debug/zio-lsp
./tools/install.sh dist/zio
```

Run the staged executable from a directory outside the checkout. Inspect its `version --json` output and run a standalone Zio script. The native archive includes the CLI, language server, runtime sources, examples, and a component checksum manifest. The `native` job passes `ZIO_TARGET` to the installer so it stages binaries for the target triple.

## Release workflow

The [release workflow](../../.github/workflows/release.yml) checks that the release tag matches `v<workspace version>` and gates every publication job on verification. All jobs build the commit resolved from that tag. The native and WASM build stamps and the release metadata use the same commit, including for manually dispatched runs. A manual dispatch with `dry_run: true` builds the distribution payloads without publishing. When cutting a release, tag the verified commit and push that tag to trigger publication.

| Job | Payload |
| --- | --- |
| `native` | Archives and checksum sidecars for Linux and macOS on x86_64 and aarch64 |
| `python` | `zio-lang` CPython 3.9+ abi3 wheels attached to the GitHub release. The installed module is `zio`. |
| `crates` | `zio-core`, `zio-js`, `zio-host`, `zio-lsp`, `zio-wasi`, `zio-cli` in dependency order using `CRATES_TOKEN` |
| `npm` | `@lszio/zio-core` WASM engine, using `NPM_TOKEN` |
| `npm-cli` | `@lszio/zio` wrapper, using `NPM_TOKEN`. It fetches and verifies the native archive for its own version. |
| `docker` | Executable container at `ghcr.io/use-zio/zio` |
| `github-release` | Native archives, checksums, Python wheels, WASM payload, official pack registry and archives, and release metadata |

Verify each job when checking publication completeness. The GitHub release job depends on verified native archives and Python wheels. Crate and npm registry jobs report their results separately.

## Official package registry

The GitHub release job builds `zio/rill` and `zio/numa` from the tagged sources and packages the native matrix's `zio-mcp` binary for each target. It validates the index and archives before including `packs.zio` and `pack-*.tar.gz` in the release. After publication, package commands can select the index with `ZIO_REGISTRY=https://github.com/use-zio/zio/releases/download/<tag>/packs.zio`.

For a local Linux x86_64 rehearsal, run:

```bash
cargo build --locked -p zio-cli -p zio-mcp
bash tools/build-registry-packs.sh --cli target/debug/zio-cli -o target/registry-smoke \
  --mcp-target x86_64-unknown-linux-gnu --mcp-bin target/debug/zio-mcp --smoke-install
```

Use the resulting `target/registry-smoke/registry` directory as `ZIO_REGISTRY` for a local project. Its index resolves archives beside itself.

## Site version and build provenance

The site reads the workspace version from [Cargo.toml](../../Cargo.toml). A clean checkout with a matching `v<version>` tag is eligible for a release label. Untagged, modified, or unverifiable builds carry a development label. The footer uses `ref`, commit, and build time from the built checkout. The [build identity contract](../design/adrs.org#adr-049) defines the metadata fields and fallbacks.

```bash
node --test apps/site/src/lib/build-info.test.mjs contribs/node/zio-core/build-info.test.mjs
node apps/site/scripts/check-build-info.mjs
```

The [site deployment guide](deployment.md) covers its separate SSR image and browser smoke test.
