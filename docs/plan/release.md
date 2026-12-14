# Releasing Zio

Zio publishes three artifacts on three tag families: the language distribution `zio` (`v*`), the language server `zio-lsp` (`lsp-v*`), and the execution service `zio-mcp` (`mcp-v*`). One Release workflow resolves the component from the tag family and builds exactly that component; a tag-family release carries only its own archives (the core release additionally carries the C SDK archive), and the language archive never carries a tool binary or the SDK.

The workspace and npm packages currently use `0.0.1`. ADR-087 defines `v1.0` as the language semantics milestone; `v0.1.0` remains the first public release target and requires an explicit version decision before the release MR bumps `0.0.1` to it. Ordinary MRs do not bump versions. The release MR owns the version change, compatibility statement and changelog entry.

**Version and edition are two axes.** The release version identifies an artifact batch; it carries no semantic-compatibility promise. Semantic compatibility is carried by the package-level `edition` (`(edition 1)`, `zio.lock` schema 2 `:edition`). A release may ship several editions, and a breaking change to stable semantics requires a new explicit edition, never a silent version bump — see [roadmap.md §1](roadmap.md#1-版本轴与-edition-轴). The one-time syntax switch approved by ADR-096 and ADR-097 is a language change, not a release concern: it lands in ordinary MRs and is merged before the release; the release MR carries only the version and the artifact identity. This release guide covers the version axis only.

**Release components (target).** Release scope is four components: the language distribution `zio` (`v*`), the language server `zio-lsp` (`lsp-v*`), the execution service `zio-mcp` (`mcp-v*`), and the C embedding SDK `zio-c-embed`. The SDK is **not a tag family**: it ships as its own per-target archive inside the **core `v<version>` release**, next to the language archives. There is no fourth tag and no new protocol — the archive name is a file name, and the ABI negotiates itself through the published header (ADR-094). The SDK is required by the first release: an SDK that exists only as a local `tools/package.sh c-embed` tree is not downloadable, so external hosts cannot satisfy the "embed Zio directly" promise.

**Current gap.** The C SDK is not attached to the release yet: `release.yml` assembles only the language archives, and `zio-c-embed` exists only as a local `tools/package.sh c-embed` tree. That is first-release blocker R3 in [current.md §8](current.md#8-已知风险登记). Until the core release also assembles the SDK archive, no claim of a downloadable SDK may appear in the plan, docs or download page.

## Version policy (strict)

- The only source of truth is `[workspace.package] version` in `Cargo.toml`. Every other copy is rewritten by `tools/bump-version.sh`; no hand-edited version appears anywhere else.
- `0.0.1` is the current development baseline. Ordinary feature, fix, docs and CI MRs MUST NOT change it, any npm package version, or an internal crate requirement.
- A version change happens only in a dedicated release MR, with an explicit old → new statement, the reason, and the zioge compatibility impact (`runtime_compatible` keeps the same major.minor; a minor bump is intentional, not incidental).
- `0.0.x` patch releases require explicit maintainer approval; `0.1.0` and `1.0.0` are milestone decisions recorded in the roadmap/ADR, never inferred from a pile of changes.
- Every bump MUST run `tools/bump-version.sh <version>`, update `CHANGELOG.md`, rebuild `tools/build-wasm.sh`, pass `just version-check`, `just verify release`, and tag exactly `v<workspace version>` on the release commit. Drift is a release blocker, not a warning.
- A tag that does not match the workspace version, or a release asset carrying a different version, is rejected by the Release workflow and must be rebuilt rather than patched.

- A tag-family release carries only its own archives; the core `v*` release additionally carries the `zio-c-embed` per-target archives. The SDK archive is not selected by a tag family of its own: it is attached to the core release, carries `include/zio.h` and `lib/libzio_embed.a` plus its manifest, and the header it publishes becomes the frozen header that later compatibility runs re-link against.

## Release branch and squash flow

The release workflow accepts a pushed tag only when its commit appears on the first-parent history of `origin/release`. Develop on `main`. First merge the new workflow and Phase 1 through ordinary MRs into `main`; these remain development-version changes. For a release, create a short-lived branch from `main` at the selected commit, synchronize release versions and add the changelog there, then open one release MR targeting `release`. Squash after CI passes and tag the resulting `release` commit.

The old `release/0.3` branch is available as `archive/release-0.3`. The new `release` branch starts at `v0.5.0`. Existing tags are historical references.

## Checks and tag

The complete CI gate runs on `pull_request`. The Rust/Python/LSP/MCP job runs `just verify ci` (fmt, lint, build, contracts, LSP, MCP, contribs); the self-hosting fixed point stays a separate `selfhost` profile. The Web/WASM/npm job checks the committed browser engine version, builds the engine, and verifies the site and npm package contracts. Tag builds run asset checks and startup probes.

The Release workflow accepts `v*`, `lsp-v*`, and `mcp-v*`; there is no separate SDK tag family. It resolves the component from the tag family: `v*` is `core` and the tag must equal `v<workspace version>`; `lsp-v*` and `mcp-v*` name the tool and the version that follows is validated as semver on its own. A tool tag's version is not required to equal the workspace version — the tools keep their own release cadence — and the artifact manifest records both the tag version and the workspace version the binary was built from. Every pushed tag's commit must be on the first-parent history of `origin/release`; the core release additionally assembles the SDK archive for every native target.

`zio-lsp` is built by `zio` itself from [`apps/lsp/main.zio`](../../apps/lsp/main.zio): the release stages a bootstrap `zio`, compiles the source to `.zioc`, and appends the payload as `bin/zio-lsp`; the full LSP probe runs on that artifact. `zio-mcp` remains a Rust bootstrap implementation until the harness seam recorded in [tooling self-hosting](tooling-selfhost.md) lands. Both keep their own release cadence; an implementation replaces its bootstrap only when it passes the same live probes the release runs.

The core release also stages `zio-c-embed` from `tools/package.sh c-embed`: `include/zio.h` and `lib/libzio_embed.a`, plus its manifest, as a per-target archive attached to the same `v<version>` release. Its live probe compiles and links a C program against the staged tree on every target. The probe is the same demo the acceptance project runs, so a published SDK and a locally packaged one cannot drift.

### Candidate procedure for v0.1.0, pending approval

1. Confirm the new Release workflow and Phase 1 are merged into `main`. The default branch must have the new `workflow_dispatch` enabled before rehearsal.
2. Create a short-lived release branch from `main` at the selected commit. On that branch, synchronize the release versions and prepare the changelog for the MR targeting `release`:

   ```bash
   bash tools/bump-version.sh 0.1.0
   bash tools/build-wasm.sh
   bash tools/bump-version.sh --check
   ```

   Commit the generated WASM artifact with the version and changelog updates. Do not merge these release-only changes into `main`.
3. Squash the release MR into `release` after CI passes. Confirm the resulting commit is on `origin/release` first-parent history, all release versions agree, and the rebuilt WASM artifact is committed.
4. Rehearse with the Release workflow's `workflow_dispatch`. Select `release` as the workflow run branch so it uses the candidate workflow. Set `component` to `core`, set the independent `ref` input to the SHA of the release commit (`release_commit`) to validate, and set `tag` to `v0.1.0`. For example:

   ```bash
   release_commit="REPLACE_WITH_VERIFIED_RELEASE_COMMIT_SHA"
   gh workflow run release.yml --ref release -f component=core -f "ref=$release_commit" -f tag=v0.1.0
   ```

   Download the `release-rehearsal-v0.1.0` Actions artifact to inspect the assembled assets. This rehearsal does not publish a GitHub Release.
5. On the verified release commit, create and push the annotated tag:

   ```bash
   git switch release
   git pull --ff-only origin release
   git tag -a v0.1.0 -m "Zio v0.1.0"
   git push origin refs/tags/v0.1.0
   ```

The tag workflow checks `v<workspace version>`, the internal Cargo requirements, both npm versions, Python's workspace version inheritance, and first-parent ancestry on `origin/release`. The tag run publishes the GitHub Release after every asset uploads successfully.

### Rehearsing a tool release

Tool releases follow the same rehearsal discipline on the same workflow. Dispatch `release.yml` from `release`, naming the tool's component, the verified release commit, and the tool tag:

```bash
release_commit="REPLACE_WITH_VERIFIED_RELEASE_COMMIT_SHA"
gh workflow run release.yml --ref release -f component=lsp -f "ref=$release_commit" -f tag=lsp-v0.1.0
```

The run builds only that component for all seven native targets, runs the component's live probe on every target (`tools/lsp_probe.py` under Python, `tools/mcp_live_test.mjs` under Node), uploads the assembled assets as the `release-rehearsal-lsp-v0.1.0` Actions artifact, and publishes no GitHub Release. Pushing the tag publishes that component's GitHub Release. A tool release is never marked latest, so the language release keeps the repository's latest badge.

## Release artifacts

Four artifacts in scope; three ship as tag-family releases today and the SDK is required as an additional per-target archive in the core `v*` release (R3). The language release also fans out into the distribution channels: Homebrew, Guix, and pacman, with nfpm retained for `.deb` and `.rpm`.

Every archive is named `<component>-<version>-<target>.<ext>`:

- the component is `zio` for the language distribution, `zio-lsp` or `zio-mcp` for the tools, and `zio-c-embed` for the C embedding SDK archive;
- the version is the release tag without its `v` (`v0.7.5` → `0.7.5`);
- the target is the Rust triple, the single platform identity: `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-apple-darwin`, `aarch64-apple-darwin`, `x86_64-pc-windows-msvc`;
- the extension is `.tar.gz` on Unix and `.zip` on Windows.

The archive's top directory is the archive basename, so extraction produces `<component>-<version>-<target>/`. The checksum sidecar is `<archive>.sha256`. Every step of the release (staging directory, tar/zip, artifact upload, smoke and probe paths, checksums, channel templates) uses these names.

- `zio` (`v*`, workflow `Release`) — seven native archives `zio-<version>-<target>.tar.gz` (`.zip` on Windows) for GNU and musl Linux on x86_64 and aarch64, macOS on arm64 and x86_64, and Windows x86_64, each with a checksum sidecar. Every archive carries one launcher binary, `bin/zio` (beside the `zio-env` PATH helpers), the `share/zio` standard language resources (libraries, std and toolchain sources, Tree-sitter grammar, docs design/book, examples, and the pack registry), the `share/tensor` backend resource, and `manifest.json`. No language-server or MCP binary is staged or smoke-tested here.
- `zio-lsp` (`lsp-v*`, workflow `Release`) — one archive `zio-lsp-<version>-<target>` per native target containing the self-built `bin/zio-lsp` and `manifest.json`, with a checksum sidecar.
- `zio-mcp` (`mcp-v*`, workflow `Release`) — the same shape as `zio-mcp-<version>-<target>` containing `bin/zio-mcp`.
- `zio-c-embed` (required, per-target archive in the core `v*` release; not a tag family) — one archive `zio-c-embed-<version>-<target>` per native target containing `include/zio.h`, `lib/libzio_embed.a` and `manifest.json`, with a checksum sidecar. The published header is the frozen header that ADR-094's compatibility check re-links against on every later ABI change. The archive carries no `bin/` binary and no channel metadata.

The five non-musl core jobs also build one Python abi3 wheel each, and a separate WASM job builds the browser engine. The core release assembly job reuses those uploaded artifacts to build the distribution channels:

- `.deb` and `.rpm` packages, rendered by nfpm from [`contribs/packaging/nfpm.yaml`](../../contribs/packaging/nfpm.yaml) for the x86_64 and aarch64 GNU archives (nfpm is retained for deb/rpm);
- `zio.rb`, the Homebrew formula rendered from [`contribs/packaging/homebrew/zio.rb.tmpl`](../../contribs/packaging/homebrew/zio.rb.tmpl);
- `PKGBUILD`, the pacman package definition rendered from [`contribs/packaging/pacman/PKGBUILD.in`](../../contribs/packaging/pacman/PKGBUILD.in) for `zio-<version>-x86_64-unknown-linux-gnu`;
- `zio.scm`, the Guix package definition rendered from [`contribs/packaging/guix/zio.scm.in`](../../contribs/packaging/guix/zio.scm.in) for the same archive;
- the official `zio/rill` and `zio/numa` packs, and `release-info.json`.

Every channel template is authoring source, never a shipped artifact with placeholders: the release renders `zio.rb`, `PKGBUILD`, and `zio.scm` from the exact version, archive URL, and archive SHA-256, and the job fails if any `{{...}}` placeholder survives. The three rendered files are release assets of the language release, and `release-info.json` records them like every other asset. A tool release renders and attaches none of them. The metadata records each asset's size, SHA-256, and download URL alongside the tag, commit, and build time. Tool releases deliberately publish no wheel, `.deb`, `.rpm`, registry pack, or channel metadata: those belong to the language release. GitHub Release is the distribution channel, with Homebrew, pacman, and Guix consuming the rendered files and nfpm covering deb/rpm.

The `@lszio/zio` npm package downloads the core archive and exposes the `zio` bin only. It publishes no `zio-lsp` bin: editors install the language server from the independent `lsp-v*` release and put it on PATH, where `zio lsp` finds it.

The self-host status of the tools is recorded in [tooling self-hosting](tooling-selfhost.md): `zio-lsp` is Zio-built, `zio-mcp` is still the Rust bootstrap.

## Download-page snapshot

The download page lists assets for published releases that carry `release-info.json`. Refresh `apps/site/src/data/release-latest.json` with `node apps/site/scripts/fetch-release.mjs`. If the build cannot fetch metadata, it uses the committed snapshot. Tool releases publish no `release-info.json`, so the download page never offers them as a language download.

## Site provenance

The site reads the workspace version from [Cargo.toml](../../Cargo.toml). A clean checkout with a matching `v<version>` tag is eligible for a release label. Untagged, modified, or unverifiable builds carry a development label. The footer uses `ref`, commit, and build time from the built checkout. The [build identity contract](../design/adrs.org#adr-049) defines the metadata fields and fallbacks.

The [site deployment guide](deployment.md) covers its SSR image and browser smoke test.
