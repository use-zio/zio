# Releasing Zio

The workspace and npm packages currently use `0.7.5`. ADR-087 defines `v1.0` as the language semantics milestone. The proposed `v0.1.0` first release is pending a versioning decision because it would move the package version below `0.7.5`. Use the current version for development. The `v0.1.0` procedure below is a candidate rehearsal plan and requires an explicit version decision before use. Ordinary MRs do not bump versions. The release MR owns the version change and changelog entry.

## Release branch and squash flow

The release workflow accepts a pushed `v*` tag only when its commit appears on the first-parent history of `origin/release`. Develop on `main`. First merge the new workflow and Phase 1 through ordinary MRs into `main`; these remain development-version changes. For a release, create a short-lived branch from `main` at the selected commit, synchronize release versions and add the changelog there, then open one release MR targeting `release`. Squash after CI passes and tag the resulting `release` commit.

The old `release/0.3` branch is available as `archive/release-0.3`. The new `release` branch starts at `v0.5.0`. Existing tags are historical references.

## Checks and tag

The complete CI gate runs on `pull_request`. The Rust/Python/LSP job includes the self-hosting fixed-point tests. The Web/WASM/npm job checks the committed browser engine version, builds the engine, and verifies the site and npm package contracts. Tag builds run asset checks and startup probes.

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
4. Rehearse with the Release workflow's `workflow_dispatch`. Select `release` as the workflow run branch so it uses the candidate workflow. Set the independent `ref` input to the SHA of the release commit (`release_commit`) to validate, and set `tag` to `v0.1.0`. For example:

   ```bash
   release_commit="REPLACE_WITH_VERIFIED_RELEASE_COMMIT_SHA"
   gh workflow run release.yml --ref release -f "ref=$release_commit" -f tag=v0.1.0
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

## Release assets

The GitHub Release contains seven native archives and checksum sidecars: GNU and musl Linux on x86_64 and aarch64, macOS on arm64 and x86_64, and Windows x86_64. Every native job stages the CLI, LSP, MCP service, runtime sources, and manifest, then runs native startup smoke checks. The five non-musl native jobs also build one Python abi3 wheel each. A separate WASM job builds the browser engine.

The release assembly job reuses those uploaded artifacts to build `.deb` and `.rpm` packages, the Homebrew formula, official packs, and `release-info.json`. The metadata records each asset's size, SHA-256, and download URL alongside the tag, commit, and build time. GitHub Release is the distribution channel.

## Download-page snapshot

The download page lists assets for published releases that carry `release-info.json`. Refresh `apps/site/src/data/release-latest.json` with `node apps/site/scripts/fetch-release.mjs`. If the build cannot fetch metadata, it uses the committed snapshot.

## Site provenance

The site reads the workspace version from [Cargo.toml](../../Cargo.toml). A clean checkout with a matching `v<version>` tag is eligible for a release label. Untagged, modified, or unverifiable builds carry a development label. The footer uses `ref`, commit, and build time from the built checkout. The [build identity contract](../design/adrs.org#adr-049) defines the metadata fields and fallbacks.

The [site deployment guide](deployment.md) covers its SSR image and browser smoke test.
