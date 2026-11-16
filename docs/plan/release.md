# Releasing Zio

Zio is a semantically independent general-purpose Lisp. Rust supplies the
bootstrap implementation, runtime mechanisms and trusted host. The current
release produces a native distribution built by `tools/install.sh` (two Linux
archives, x86_64 and aarch64), a browser engine built by `tools/build-wasm.sh`
(published as the `@lszio/zio-core` npm package and attached to the GitHub
release), six crates, the `@lszio/zio` npm CLI wrapper that downloads the
matching native archive, and a Docker image. All of it comes from the same
tagged commit; the tag is checked against the workspace version before
anything is built. These are the existing release paths, not yet the unified
complete developer distribution described below. Capability status is
authoritative in [feature-matrix.md](feature-matrix.md); this page only
describes how releases are produced.

The accepted next distribution contract is
[distribution, targets and embedding](history/specs/2026-10-20-zio-distribution-targets-embedding.md).
It plans one public Rust integration/bootstrap package (name not yet chosen),
two npm packages (`@zio-lang/zio-cli`, `@zio-lang/zio-core`) and same-version
GitHub full developer distributions plus a separate WASM subset. These are
targets, not migrated or published names. Internal workspace crates need not
collapse, but the public Rust package must work without unpublished private
path dependencies or a checkout-only facade.

## v0.2.2 — alpha preview release

v0.2.2 is a language/toolchain **alpha preview**: the GitHub release is a
prerelease and npm packages publish under the `alpha` dist-tag, both despite
the plain numeric version; the Docker image is tagged with the exact version
only. Other suffix-prerelease distributions are handled the same way. Stable
`latest` never changes: `npm install @lszio/zio` / `@lszio/zio-core` keeps
resolving to the last stable release. Fetch this preview with `@alpha` or
the explicit `@0.2.2` version.

Scope — what this preview claims:

- Zio is a semantically independent general-purpose Lisp; Rust supplies the
  bootstrap and trusted host.
- **Experimental and included**: language core (reader/evaluator/compiler),
  structured query, `zio fmt`, LSP, bytecode runtime, first-stage
  self-hosting, runtime images, native application export, and native JS
  (embedded QuickJS).
- Browser WASM ships as a separate experimental artifact (`@lszio/zio-core`),
  not inside the native archives; native distributions cover Linux x86_64
  and aarch64.
- **Explicitly not claimed**: Rust-free bootstrap, long-session reliability,
  remote restart, standard MCP, full isolation, or a complete package
  manager. `inline`/tagged foreign-source blocks, the Rust/Python/Go engine adapters and JIT remain planned.

Local release-profile acceptance (2026-10-17): a clean temporary directory
with only the installed tree on `ZIO_PATH` passed exact integer arithmetic,
structured help, library loading, dynamic eval, native JS, native application
export (49/50), and a real LSP session. Installed `self-build --verify`
produced byte-identical Stage 1/2/3 files (739890 bytes each), with known
answers `sum=10` and `closure=15`. This supersedes the earlier debug-profile
120-second timeout; cross-platform release artifacts still require CI and
post-publication verification.

The corrected candidate passed all 410 workspace tests, Rust formatting,
CI-parity Clippy, npm package-layout/provenance checks and workflow validation.
A real Chromium run observed browser-bundle console output 49/50 and persistent
REPL evaluation yielding 42. A release-blocking infinite-eval timeout was fixed
at the shared fuel checkpoint: a 20 ms unlimited-fuel run returns `TimedOut`
and the same session subsequently returns 42. This does not add hard interruption
of native calls or complete compile/image budgets.

The release lockfile also updates `rustls` from 0.23.44 to 0.23.45 for
[GHSA-2mjx-qc3c-rqvc](https://github.com/advisories/GHSA-2mjx-qc3c-rqvc),
the TLS 1.3 handshake encryption-level validation advisory.

Post-publication archive metadata correction: the initial native manifests
listed `manifest.json` as a component and therefore contained an impossible
self-checksum. The two GitHub archives and outer checksum assets were replaced
with manifests excluding that entry; all other 97 files in each archive are
byte-identical. The v0.2.2 tag, executables, npm packages, crates and container
are unchanged. The installer now excludes its output manifest, and
`tools/smoke-toolchain-artifacts.sh` verifies every installed component size
and hash. The archive's outer checksum authenticates the manifest itself.

Public documentation on `main` can be newer than the tagged release.
README and package-description corrections in source do not replace immutable
npm/crates versions; registry metadata changes with the next publication.
The site's footer identifies the actual documentation build independently
from the alpha release linked by its installation guide.

Current source is newer than that historical alpha scope: `zio-mcp` now
implements the standard stdio MCP lifecycle (`initialize`,
`notifications/initialized`, `tools/list`, `tools/call`) and six harness tools.
The alpha's “standard MCP not claimed” statement above remains a release-time
record, not the current implementation status. Local condition/restart now has
AST, source-defined metacircular and explicit bytecode synchronous paths, with
shared behavior contracts in `meta_condition_contract.rs` and
`vm_condition_contract.rs`. The explicit VM also runs wire-roundtripped recovery
programs and source-less `.zioc` native applications; source-input bundles use
the AST and are not evidence of compiled parity. Legacy `try/catch` now leaves
restart control transfers to their binding scope. These source changes do not
replace published artifacts. Budget/cancellation conditions and remote restart
remain unfinished; no published-WASM acceptance is claimed.

## Complete distribution target (planned)

The [language and toolchain design](history/specs/2026-10-11-zio-language-toolchain-design.md)
and [implementation plan](history/plans/2026-10-11-zio-language-toolchain.md)
define two separate goals: a Zio metacircular evaluator and self-hosting
compiler; and runtime image save/restore with application bin/WASM export.
The repository has a bytecode runtime, a first-stage self-hosted compiler
(L02 verified: `zio self-build --verify`), runtime image save/restore
(M00–M02 verified: `zio image save/inspect/run`), application export
(A00–A02: `zio build --target native|browser|wasm-wasi`), LSP and tree-sitter
resources — at the levels [feature-matrix.md](feature-matrix.md) records.
None of that is evidence that the complete one-install developer distribution
(D00/D01), a Rust-free bootstrap, or optimizing ZIR/JIT has been delivered;
those remain targets. The M00–M02, L02 and A00–A02 statuses are historical
acceptance recorded in the feature matrix, not re-run for this document.

The planned complete developer package includes the interpreter, compiler,
LSP, syntax resources, WASM and documentation in one release and one version.
The unified CLI target covers `compile/build/image/self-build/fmt/lsp/mcp`;
`zio mcp` is not implemented yet (current entry: standalone `zio-mcp`).
The public WASM filename is `zio_core.wasm`; issue #33 renames wasm-bindgen's
`zio_core_bg.wasm` default onto the public name at build time (breaking — no
legacy alias is kept). This round does not migrate registries or republish
0.2.2.
External interpreted and compiled languages integrate through engine libraries;
`inline` denotes foreign-code entry, not necessarily immediate `eval`.
Native JavaScript is already bundled this way (J00: a QuickJS realm via the
`zio-js` crate, installed in the CLI's script context as `js/*`), but there is
no evaluation of arbitrary Rust source, no `inline`/tagged-source tooling, and no
bundled Rust/Python/Go engine adapter yet. Some CLI/API proposals in the design are now
available commands (`zio image save/inspect/run`, `zio compile`, `zio build`,
`zio self-build`, `zio fmt`, `zio lsp`); the rest remain proposals, not
commands a user can run. Compiler self-bootstrap does not mean Rust-free
runtime/bootstrap or compiling on an MCU.

Minimal application artifacts are a different product:

- Application export carries code as a JSON payload — source text, a portable
  module, or a restored image — appended to the runtime binary (native), or
  embedded in one HTML file (browser). It is not machine-code AOT: optimizing
  ZIR and JIT are planned.
- Application bin/WASM artifacts do not carry LSP or other development tools.
  Dynamic evaluation, modules and foreign engines must be retained according
  to actual application dependencies; they cannot be removed merely because
  the application was compiled.
- Browser WASM and WASI are distinct targets with distinct host capabilities.
  JavaScript is available on both native and browser paths, but the surfaces
  differ: the native CLI binds an embedded QuickJS realm (J00) with explicit
  `js/*` operations, while the browser engine resolves dotted `js/…` symbols
  against the page and is interpreter-only. Cross-host parity for the compiled
  execution surface (J01) remains a separate target.
- Images must preserve object sharing, cycles and closures. External resources
  require explicit reconstruction or saving must be rejected; restoring an
  image must obtain fresh host grants rather than restoring authority.
- Additional planned application/integration outputs are embedded libraries,
  firmware and importable JS/Python host modules. Host modules first wrap the
  Zio runtime/compiled artifact; they are not runtime-free source transpilation.
  Outbound FFI (Zio calls a foreign language), inbound embedding (Rust/JS calls
  Zio directly), and true transpilation are independent contracts. Rust/JS
  embedding builds on existing `language_context` / `eval_source` and
  `ZioSession`; the unified value/error/ownership/capability API is still planned.

Support is declared by OS + CPU + ABI/toolchain + runtime profile + board
(where applicable), not by “ARM support” alone. Linux GNU x86_64/aarch64 are
already released; Windows/macOS/ARM32 remain planned. ESP32 uses Xtensa or
RISC-V, not ARM: `std`/`no_std` viability is unproven. MCU work starts with
development-host cross-built precompiled logic, then separately measures
dynamic evaluation, heap/stack/time/watchdog budgets and safe firmware updates;
hard-real-time behavior is not claimed. None of those future targets is a
prerequisite for the current alpha. See the accepted contract for the matrix
and ZIO-016/017/030–034 acceptance; explore it on the site's [roadmap](/roadmap/).

Groiz is an independent project ([use-zio/groiz](https://github.com/use-zio/groiz)),
not carried in this repository and not a required component of the language
distribution target.

## Before tagging

```bash
cargo test --workspace                        # must be green
cargo test -p zio-core --test self_hosting    # the compiler compiles itself
python3 tools/lsp_probe.py target/debug/zio-lsp   # a real LSP session
./tools/install.sh dist/zio                   # assemble locally and run it
```

The distribution is meant to run without the checkout. Verify that
rather than assume it. The shipped Zio sources are not
formatter-canonical yet: `zio fmt --check` reports which files would
move, and `zio fmt --write share/zio/` is the safe one-liner. The
formatter is delivered as a user tool, not a build step.

```bash
cd "$(mktemp -d)"
/path/to/dist/zio/bin/zio script.zio          # language
```

## Cutting a release

```bash
# 1. Cargo.toml is authoritative; sync Cargo.lock and npm manifests too.
version=$(awk -F'"' '/^version/ {print $2; exit}' Cargo.toml)
git commit -am "release: v$version"
git tag "v$version"
git push origin main --tags
```

Pushing the tag triggers `.github/workflows/release.yml`:

| Job | What it does |
|---|---|
| `plan` | Checks the tag equals `v<workspace version>`; stops otherwise |
| `verify` | Full test suite, self-hosting contracts, LSP session |
| `native` | Two Linux targets: x86_64 and aarch64 |
| `crates` | Publishes `zio-core`, `zio-js`, `zio-host`, `zio-lsp`, `zio-wasi`, `zio-cli`, in that order; a version already on the registry is a skip, a rate limit is retried |
| `npm` | Publishes `@lszio/zio-core`, the WASM engine |
| `npm-cli` | Publishes `@lszio/zio`, the CLI wrapper that downloads the matching platform archive |
| `docker` | Pushes `ghcr.io/use-zio/zio` |
| `github-release` | Attaches the archives, checksums and the WASM payload (`manifest.json` travels inside each archive, not as a separate asset) |

Every job is gated on `verify`, so a broken test run publishes nothing.
`workflow_dispatch` with `dry_run: true` builds and packages everything —
native archives, WASM and CLI npm staging, the Docker image and the GitHub
release payload — but skips registry publishing: the `crates` job is skipped
entirely in dry-run (its registry-order dependency chain is exactly what the
dry run exists to avoid), and neither npm job publishes. It is the way to
check every payload without cutting a release.

The `crates` job is strict: an unpublished package stops that job rather
than warning, because a silently missing Rust library is a release that
claims a surface it did not deliver. It is also re-runnable — a version
already on the registry is a skip, and a crates.io rate limit is waited
out (the first attempt at 0.2.0 published five crates and was refused
the sixth) — and both npm jobs skip a version that is already published,
for the same reason: an immutable version must not turn a re-run red.
The `loom` transport adapter no longer belongs to this repository's
release surface at all: it moved to [use-zio/loom](https://github.com/use-zio/loom)
(2026-11-09 package layering review) together with the `libs/loom`
packages and the `apps/loom` app. Beyond removing the crates.io naming
conflict, nothing changes for this workflow — the published set was
already zio-core / zio-host / zio-js / zio-lsp / zio-wasi / zio-cli.

The `native` job passes `ZIO_TARGET` to `tools/install.sh`, which builds
for that triple and installs from `target/<triple>/release`. An
installer that rebuilt for the runner's own host would ship the host's
binary in a cross-compiled archive: an x86_64 macOS archive carrying an
arm64 binary is a wrong answer that looks like success.

The release matrix also builds macOS (aarch64 and x86_64). `zio-host`
compiles there since 2026-10-31: the errno, `O_PATH`, `getrandom` and
`close_range` call sites carry macOS branches (`__error`, canonicalize,
`getentropy`, a `fcntl` CLOEXEC sweep), and capability roots keep both
the granted and the canonical spelling of a directory, because macOS
symlinks `/tmp` into `/private/tmp`. What macOS archives do not have is
namespace isolation: `restrict`ed process execution refuses with
`capability-denied` on non-Linux hosts rather than pretending, so a
macOS run is honest about the boundary it lacks. Windows remains
unbuilt for the same reason as before — an implementation gap, not a
stub.

## The native archive

```
bin/zio            the language: REPL, script runner, bounded candidate runner
                   (--emit-framed), application launcher (--app),
                   image save/inspect/run, compile, build and self-build
bin/zio-lsp        the language server (zio lsp starts this too)
bin/zio-env.sh     PATH and ZIO_PATH for the installed tree
bin/zio-env.ps1    the same, for PowerShell; staged only when built for a
                   Windows triple, which the release matrix never does
share/zio/         stdlib, libraries, toolchain sources, grammar, docs, examples
share/zio/std/     the stdlib source (embedded in the binary at build time)
share/zio/langs/   the metacircular interpreter and compiler sources
share/zio/grammar  Tree-sitter grammar and queries
share/zio/docs     documentation
share/zio/examples runnable and documentary examples
share/tensor/      the tensor backend resource
manifest.json      version, commit, target, profile, and a checksum per component
```

## Crates

`cargo publish` needs a `CRATES_TOKEN` repository secret with publish
scope. The `crates` job is strict: a package that fails to publish stops
that job rather than warning, because a release that silently omitted a
Rust library would claim a surface it did not deliver. It does not stop
the rest — `github-release` needs `plan`, `verify` and `native`, so the
archives and the GitHub release still appear, and the red job is what
says which crate is missing.

## Publish surfaces

| Surface | Artifact | Job |
|---|---|---|
| Executables | Two Linux archives, x86_64 and aarch64 (`bin/zio`, `bin/zio-lsp`, `bin/zio-env.sh`, `share/zio/…`, `share/tensor/`, `manifest.json`), with checksums | `native` |
| Executable container | `ghcr.io/use-zio/zio` with `zio` on PATH | `docker` |
| Rust execution library | [`zio-core`](https://crates.io/crates/zio-core), `zio-js`, `zio-host`, `zio-lsp`, `zio-wasi`, `zio-cli` on crates.io; the `wasm` feature builds the browser engine | `crates` (needs `CRATES_TOKEN`) |
| npm CLI | `@lszio/zio` — on first run downloads the release archive matching the installed version, verifies it against the published checksum, unpacks and runs `zio` | `npm-cli` (needs `NPM_TOKEN`) |
| npm engine | `@lszio/zio-core` — the four wasm-bindgen files (`zio_core.js`, `zio_core.d.ts`, `zio_core_bg.wasm`, `zio_core_bg.wasm.d.ts`), separate from the native archives; `ZioSession` locates and loads the Zio runtime in browsers and Node | `npm` (needs `NPM_TOKEN`) |
| Single-file apps | `zio build INPUT --target native|browser|wasm-wasi -o APP` | produced by users |

The npm job publishes only after `verify`; the version is synced from the
tag at staging time. `NPM_TOKEN` must exist as a repository secret or
that job fails while every other job stands.

## What CI checks that a local run often skips

- `cargo fmt --check` and `cargo clippy -D warnings`
- the WASM engine actually builds (`wasm-bindgen` is a separate binary
  from the compiler, so CI installs it explicitly)
- the library contracts in `langs/cli/tests/libs/*.zio`
- a real stdio language-server session, including the check that a
  document containing `(eval (spit ...))` is analyzed as text and never
  runs

## Site version and build provenance

The site reads its language version from `[workspace.package].version` in
`Cargo.toml`; there is no separately maintained page version. A build is
classified as a tagged release only when its commit has the matching
`v<version>` tag and its working tree is clean. Within that category,
0.2.2 and suffix-prerelease versions are labelled **预发布**, not **正式版**,
matching the publication channel. Untagged, modified or unverifiable builds
are labelled **开发版**. The footer shows the documentation build's branch,
commit link and whether it includes uncommitted changes; a page naming the
latest alpha does not turn a newer documentation build into that release.

Local builds read Git metadata. Source archives and Docker builds without
Git show unavailable provenance unless CI supplies these build variables:

| Variable | Value |
|---|---|
| `ZIO_BUILD_COMMIT` | Full hexadecimal commit SHA |
| `ZIO_BUILD_BRANCH` | Branch name; empty for detached HEAD |
| `ZIO_BUILD_TAG` | Exact tag on the built commit, such as `v0.2.0` |
| `ZIO_BUILD_DIRTY` | `true` or `false`; omit if cleanliness is unknown |

CI must derive these values from the checkout it actually builds, not from
the latest branch tip or a requested tag. The site Dockerfile accepts the
same names as build arguments and copies `Cargo.toml` for the version.
Metadata is embedded at build time; rebuilding is required to update it.
Historical documentation-version switching is not provided.

Check release classification with:

```sh
node --test apps/site/src/lib/build-info.test.mjs
```
