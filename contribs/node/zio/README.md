# @lszio/zio

The Zio language toolchain. The package carries no binaries of its own:
on first run it downloads the release archive that matches the installed
version, verifies it against the published checksum, and runs the `zio`
inside it.

## Install

```bash
npm install -g @lszio/zio
```

Pin a published version with `@lszio/zio@<version>`. The `alpha` channel is used for tagged prereleases. See the [release guide](https://github.com/use-zio/zio/blob/main/docs/plan/release.md) for artifact and publication status.

```bash
zio program.zio          # run a script
zio                     # REPL
zio fmt program.zio     # format (--write writes back, --check checks)
zio lsp                 # start the zio-lsp installed from lsp-v*
```

The `zio-lsp` language server is not part of this package. Install it from the independent `lsp-v*` release — one archive per target, named `zio-lsp-<version>-<target>.<ext>` — and put `zio-lsp` on PATH; `zio lsp` and editor clients then start that server. The artifact split and its release cadence are documented in the [release guide](https://github.com/use-zio/zio/blob/main/docs/plan/release.md).

Note: `zio` runs scripts by file path or stdin (`-`); there is no
`--eval` mode.

## Platforms

The release publishes archives for seven native targets, named
`zio-<version>-<target>.<ext>` — for example
`zio-0.7.5-x86_64-unknown-linux-gnu.tar.gz`. Each archive has a
`.sha256` sidecar, and unpacks to a top directory named after the
archive basename:

| target | extension |
| --- | --- |
| `x86_64-unknown-linux-gnu` | `.tar.gz` |
| `aarch64-unknown-linux-gnu` | `.tar.gz` |
| `x86_64-unknown-linux-musl` | `.tar.gz` |
| `aarch64-unknown-linux-musl` | `.tar.gz` |
| `x86_64-apple-darwin` | `.tar.gz` |
| `aarch64-apple-darwin` | `.tar.gz` |
| `x86_64-pc-windows-msvc` | `.zip` |

The wrapper resolves five of those by `process.platform` and
`process.arch`: glibc Linux `x64` and `arm64`, macOS `x64` and `arm64`,
and Windows `x64`. The musl Linux builds are published but not selected
by the wrapper; on those hosts download the target's archive from the
release directly. Downloads need `curl` (or a curl-compatible tool) and,
for `.tar.gz` archives, `tar` on PATH. On a host pair with no matching
entry the wrapper reports the lookup failure rather than pretending to
run.

The engine as WebAssembly shares the same core — bytecode VM, macros and
the self-hosting compiler frontend — but runs on its own host surface
(session API in browser and Node, not the native host). It is published
separately as [`@lszio/zio-core`](https://www.npmjs.com/package/@lszio/zio-core).

Documentation and the language reference live in the
[Zio repository](https://github.com/use-zio/zio).
