# Releasing Zio

The [Release workflow](../../.github/workflows/release.yml) selects one component per tag family. `v*` builds the language distribution `zio`, `lsp-v*` builds the language server `zio-lsp`, and `mcp-v*` builds the execution service `zio-mcp`. The language archive contains neither tool binary.

The workspace and both npm packages are at the `0.0.1` development baseline. `v0.1.0` is the first public release target (M1), pending acceptance and an explicit version decision. The full-stack ecosystem milestone `v1.0` (M2) depends on M1 passing its exit gates. [Roadmap §3](roadmap.md#3-阶段依赖与退出) defines the goals and exit criteria for both milestones.

**Version and edition are two axes.** A release version identifies an artifact batch. The package-level `edition` (`(edition 1)`, `zio.lock` schema 2 `:edition`) governs language semantics. A breaking change to stable semantics requires an explicit new edition, as described in [roadmap §1](roadmap.md#1-版本轴与-edition-轴). The one-time syntax switch approved by ADR-096 and ADR-097 belongs in ordinary MRs before the release and keeps `edition 1`.

**C SDK delivery is a first-release blocker (R3).** The core release workflow stages a per-target SDK archive beside the language archive: [`tools/package.sh c-embed`](../../tools/package.sh) produces `include/zio.h`, the target's static library, the example host program and the module it loads, and `manifest.json`; the workflow verifies that exact file set, packs `zio-c-embed-<version>-<target>` with its own checksum sidecar, and runs an external C host against the **packed** archive ([`tools/c-embed-archive-probe.sh`](../../tools/c-embed-archive-probe.sh)). That is workflow source in the working tree, not a published artifact, and a local build is no release evidence. [R3](current.md#8-已知风险登记) stays open until a candidate archive downloaded from the rehearsal artifact compiles, links and runs an external host, and the first published header is preserved for later compatibility runs. Do not advertise a downloadable SDK before the core release publishes it.

## Version policy (strict)

- The only source of truth is `[workspace.package] version` in `Cargo.toml`. Every other copy is rewritten by `tools/bump-version.sh`; no hand-edited version appears anywhere else.
- `0.0.1` is the current development baseline. Ordinary feature, fix, docs and CI MRs MUST NOT change it, any npm package version, or an internal crate requirement.
- A dedicated release MR must state the old and new versions, the reason for the change and the `.zioge` compatibility impact. `runtime_compatible` requires matching major and minor versions. The `0.0.1` → `0.1.0` transition makes old `0.0.x` containers incompatible with the `0.1.0` runtime even within `edition 1`. Confirm this break explicitly and rebuild the containers from source with the new toolchain.
- A patch bump preserves that version check. Each `0.0.x` release requires separate, explicit maintainer approval. The `0.1.0` and `1.0.0` milestones each require their own roadmap or ADR decision.
- Every bump MUST use `tools/bump-version.sh <version>`, update `CHANGELOG.md`, rebuild WASM with `apps/site/scripts/build-wasm.sh` and pass `just version-check` and `just verify release`. `just version-check` runs `bash tools/bump-version.sh --check`. Version drift blocks release. Tag the verified release commit exactly `v<workspace version>`.
- The workflow rejects a core tag that differs from the workspace version. Rebuild any asset that disagrees with its release tag. Tool tags follow their own version rules below.

## Release branch and squash flow

The release workflow accepts a pushed stable tag only when its commit appears on the first-parent history of `origin/release`; a pre-release tag (`v0.0.2-rc.1`, `v0.1.0-alpha.1`) is accepted from the first-parent history of `origin/main` instead, as described under [Pre-release procedure](#pre-release-procedure). Develop on `main` and merge implementation and workflow changes there through ordinary MRs at the development version. For a release, create a short-lived branch from `main` at the selected commit, synchronize release versions and add the changelog there, then open one release MR targeting `release`. Squash after CI passes and tag the resulting `release` commit after rehearsal.

The old `release/0.3` branch is available as `archive/release-0.3`. The new `release` branch starts at `v0.5.0`. Existing tags are historical references.

## Checks and tag

The complete CI gate runs on `pull_request`. The Rust/Python/LSP/MCP job runs `just verify ci` (fmt, lint, build, contracts, LSP, MCP, contribs); the self-hosting fixed point stays a separate `selfhost` profile. The Web/WASM/npm job checks the committed browser engine version, builds the engine, and verifies the site and npm package contracts. Tag builds run asset checks and startup probes.

For `v*`, the tag must equal `v<workspace version>`. For `lsp-v*` and `mcp-v*`, the workflow validates the version after the prefix independently. Each tool manifest records the tag version in `version` and the workspace version in `source_version`. A manual rehearsal checks the component and tag against the selected ref. Only a tag push enforces first-parent ancestry: `origin/release` for a stable version, `origin/main` for a pre-release.

`zio-lsp` is built by `zio` itself from [`apps/lsp/main.zio`](../../apps/lsp/main.zio): the release stages a bootstrap `zio`, compiles the source to `.zioc`, and appends the payload as `bin/zio-lsp`; the full LSP probe runs on that artifact. `zio-mcp` remains a Rust bootstrap implementation until the harness seam recorded in [tooling self-hosting](tooling-selfhost.md) lands. Both keep their own release cadence; an implementation replaces its bootstrap only when it passes the same live probes the release runs.

### First-release prerequisites

Before tagging `v0.1.0`, satisfy the [M0 and M1 gates](roadmap.md#3-阶段依赖与退出). On one named native target (Linux x86_64 by default), use the release build to demonstrate clean installation, multi-module development and diagnostics, a frozen offline build, reliable file I/O and execution on another machine without source, the original cache or a checkout. Exercise missing locks, missing dependencies and tampered digests on that same project. Record the VM semantics, three-stage self-hosting fixed point and first-release contract results. Additional platform and capability claims require their own evidence.

For [ADR-094](../design/adrs.org#adr-094), the core workflow assembles a separate `zio-c-embed` archive and checksum per target alongside the language archives under the same `v<version>` tag. There is no SDK tag family. Each archive carries the published header, the target's static library, an external host program and the module that host loads — enough to compile, link and run without the checkout. Before tagging, take the downloaded rehearsal archive on the named target and compile and link an external C host using only the packaged header and library. Verify that it can call an exported Zio function and rejects an incompatible ABI without relying on the checkout. Preserve the first published header for compatibility runs against later libraries.

The Linux x86_64 GNU job unpacks the checksummed core archive and runs its `share/zio/examples/acceptance/cli-tool/run.sh` with the installed tree and a new delivery directory. The project builds a multi-module CLI application against a real lock, refuses the missing lock, the missing cache and the tampered digest before the application runs, installs offline and frozen under a network namespace, and compares the lock bytes before and after. The build needs Linux user and network namespaces. A separate runner downloads only `count` and `expected`, restores the executable bit, runs `env -i ./count > actual` and compares `cmp expected actual`. The `cli-delivery` test artifact stays out of the release assets. Record the run URL and both runner results for the candidate. A local container run alone does not establish execution on another machine.

The same release-archive discipline governs the acceptance projects: the local gate stages core and SDK with `--profile release`, packs and unpacks them outside the checkout, and runs them with a cleared environment from an unrelated working directory. The candidate's own record must carry the released archive's digest, not the local tree's.

### Candidate procedure for v0.1.0, pending approval

1. Confirm explicit approval for `0.0.1` → `0.1.0` and its `.zioge` impact. Merge the required implementation and workflow changes, including SDK assembly, into `main` at the development version. The default branch must have `workflow_dispatch` enabled before rehearsal.
2. Create a short-lived release branch from `main` at the selected commit. Record the compatibility break and rebuild instructions in `CHANGELOG.md`. Synchronize the release versions and rebuild WASM for the MR targeting `release`.

   ```bash
   bash tools/bump-version.sh 0.1.0
   bash apps/site/scripts/build-wasm.sh
   just version-check
   just verify release
   ```

   Commit the generated WASM artifact with the version and changelog updates. Do not merge these release-only changes into `main`.
3. Squash the release MR into `release` after CI passes. Confirm the resulting commit is on `origin/release` first-parent history, all release versions agree, and the rebuilt WASM artifact is committed.
4. Rehearse with the Release workflow's `workflow_dispatch`. Select `release` as the workflow run branch so it uses the candidate workflow. Set `component` to `core`, set the independent `ref` input to the SHA of the release commit (`release_commit`) to validate, and set `tag` to `v0.1.0`. For example:

   ```bash
   release_commit="REPLACE_WITH_VERIFIED_RELEASE_COMMIT_SHA"
   gh workflow run release.yml --ref release -f component=core -f "ref=$release_commit" -f tag=v0.1.0
   ```

   Download the `release-rehearsal-v0.1.0` Actions artifact. Check the language and SDK archives, checksums and `release-info.json`. Complete the first-release prerequisites above against the candidate, including the external C host check. A missing SDK or failed host check blocks tagging even if the workflow succeeds. A rehearsal publishes no GitHub Release; only the [pre-release procedure](#pre-release-procedure) publishes from a dispatch.
5. On the verified release commit, create and push the annotated tag:

   ```bash
   git switch release
   git pull --ff-only origin release
   git tag -a v0.1.0 -m "Zio v0.1.0" "$release_commit"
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

### Pre-release procedure

A pre-release is any tag whose version carries a semver pre-release suffix (`v0.0.2-rc.1`, `v0.1.0-alpha.1`). The same workflow builds it and publishes it as a GitHub pre-release, which never takes the `latest` badge. Its commit is verified against `origin/main` instead of `origin/release`, so it is cut from `main` without a release MR.

1. Choose the version deliberately. `0.0.2-rc.1` stays on the `0.0` minor and keeps `.zioge` `runtime_compatible` with the existing `0.0.x` containers. `0.1.0-alpha.1` is already a `0.1` version, so the `0.0.x` → `0.1.0` minor break under [Version policy](#version-policy-strict) applies to it; confirm it first. Do not tag `0.0.1-rc.1`: it sorts below the current `0.0.1` baseline.
2. On a short-lived branch off `main`, bump, rebuild WASM and verify, commit the WASM artifact with the version and changelog updates, and merge it to `main` as one version MR that states the version and its `.zioge` impact. `main` carries the pre-release version until the next bump, and the `plan` job rejects a tag that differs from the workspace version on the merged commit.

   ```bash
   bash tools/bump-version.sh 0.0.2-rc.1
   bash apps/site/scripts/build-wasm.sh
   just version-check
   just verify release
   ```

3. Dispatch the Release workflow from `main` with the merged commit and the tag. The first run is the dry rehearsal that validates provenance and assembles every asset as `release-rehearsal-v0.0.2-rc.1`; the second publishes the pre-release and creates the tag at that commit. A publish run is refused when the tag already exists at another commit.

   ```bash
   release_commit="REPLACE_WITH_VERIFIED_PRE_RELEASE_COMMIT_SHA"
   gh workflow run release.yml --ref main -f component=core -f "ref=$release_commit" -f tag=v0.0.2-rc.1
   gh workflow run release.yml --ref main -f component=core -f "ref=$release_commit" -f tag=v0.0.2-rc.1 -f publish_prerelease=true
   ```

   Alternatively push an annotated tag on the merged commit; the tag run publishes after every asset uploads.

   ```bash
   git tag -a v0.0.2-rc.1 -m "Zio v0.0.2-rc.1" "$release_commit"
   git push origin refs/tags/v0.0.2-rc.1
   ```

A tool pre-release uses the same two dispatches with its own component and tag (`component=lsp`, `tag=lsp-v0.7.5-rc.1`). The Linux packages spell the pre-release for their own tools — `.deb` and `.rpm` `0.0.2~rc.1` (nfpm does this itself from the semver version), pacman `0.0.2.rc.1` — while archive names, download URLs and `release-info.json` keep the tag version.

## Release artifacts

The current workflow produces native archives for `zio`, `zio-lsp` and `zio-mcp`, and the core release adds one `zio-c-embed` archive per target. The core release also supplies Homebrew, Guix and pacman metadata and uses nfpm for `.deb` and `.rpm` packages.

Every archive is named `<component>-<version>-<target>.<ext>`:

- the component is `zio` for the language distribution, `zio-lsp` or `zio-mcp` for the tools, and `zio-c-embed` for the C embedding SDK archive,
- the version is the part after the tag prefix (`v0.7.5` or `lsp-v0.7.5` → `0.7.5`);
- the target is the Rust triple, the single platform identity: `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `x86_64-apple-darwin`, `aarch64-apple-darwin`, `x86_64-pc-windows-msvc`;
- the extension is `.tar.gz` on Unix and `.zip` on Windows.

The archive's top directory is the archive basename, so extraction produces `<component>-<version>-<target>/`. The checksum sidecar is `<archive>.sha256`. Every step of the release (staging directory, tar/zip, artifact upload, smoke and probe paths, checksums, channel templates) uses these names.

- `zio` (`v*`, workflow `Release`) — seven native archives `zio-<version>-<target>.tar.gz` (`.zip` on Windows) for GNU and musl Linux on x86_64 and aarch64, macOS on arm64 and x86_64, and Windows x86_64, each with a checksum sidecar. Every archive carries one launcher binary, `bin/zio` (beside the `zio-env` PATH helpers), the `share/zio` standard language resources (libraries, std and toolchain sources, Tree-sitter grammar, docs design/book, examples, and the pack registry), the `share/tensor` backend resource, and `manifest.json`. No language-server or MCP binary is staged or smoke-tested here.
- `zio-lsp` (`lsp-v*`, workflow `Release`) — one archive `zio-lsp-<version>-<target>` per native target containing the self-built `bin/zio-lsp` and `manifest.json`, with a checksum sidecar.
- `zio-mcp` (`mcp-v*`, workflow `Release`) — the same shape as `zio-mcp-<version>-<target>` containing `bin/zio-mcp`.

**The SDK archive (R3).** Each `zio-c-embed-<version>-<target>` archive contains `include/zio.h`, the target's static library (`lib/libzio_embed.a` on Unix, `lib/zio_embed.lib` on Windows), the example host program `examples/host.c`, the module `examples/demo.zio` it loads, and `manifest.json`. It carries no `bin/` binary, no `share` tree and no channel metadata. The workflow verifies the staged tree's exact file set and manifest fields, and checks every packed SDK archive again before the release is assembled.

**The browser WASM artifact.** The core release's WASM job publishes `zio.js`, `zio.d.ts`, `zio.wasm`, and `zio.wasm.d.ts` as release assets alongside `zio-wasm-NOTICE.txt`. The public artifact uses the `zio` name; `@lszio/zio-core` remains the npm package name and points its `main`/`types`/`files` at those four files. The internal wasm-bindgen import namespace `./zio_bg.js` is retained because it is baked into the wasm module, not a public filename. The old `zio_core.*` public names are removed without aliases; site and npm consumers must migrate in the same change.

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
