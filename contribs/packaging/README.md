# Distribution packaging templates

This directory holds the downstream packaging templates for Zio's core
language distribution. Nothing here is installable as committed: every
file is a template that the release job renders with the version, URL
and checksum of the archives that release actually published.

## Artifact naming contract

Every published archive follows one name, and every consumer
(installers, npm packages, this directory's channels, `release-info.json`)
must agree on it:

```
<component>-<version>-<target>.<ext>
```

- `component`: `zio` (the language distribution), `zio-lsp`, `zio-mcp`.
- `version`: the release tag without its leading `v` (for example `0.7.5`).
- `target`: a Rust target triple.
- `ext`: `tar.gz` on Unix, `zip` on Windows.

Core targets:

| Target triple | Archive extension |
| --- | --- |
| `x86_64-unknown-linux-gnu` | `tar.gz` |
| `aarch64-unknown-linux-gnu` | `tar.gz` |
| `x86_64-unknown-linux-musl` | `tar.gz` |
| `aarch64-unknown-linux-musl` | `tar.gz` |
| `x86_64-apple-darwin` | `tar.gz` |
| `aarch64-apple-darwin` | `tar.gz` |
| `x86_64-pc-windows-msvc` | `zip` |

Each archive has a checksum sidecar named `<archive>.sha256`, and its
top-level directory is the archive basename (for example
`zio-0.7.5-x86_64-unknown-linux-gnu/`). Packaging templates that unpack
an archive rely on both properties.

## Channel matrix

| Channel | Template | Rendered at release as | Targets served |
| --- | --- | --- | --- |
| Homebrew | `homebrew/zio.rb.tmpl` | `zio.rb` | macOS `aarch64`/`x86_64`, Linux glibc `aarch64`/`x86_64` |
| Guix | `guix/zio.scm.in` | `zio.scm` | `x86_64-linux` (glibc) |
| pacman | `pacman/PKGBUILD.in` | `PKGBUILD` | `x86_64` glibc |
| nfpm (deb/rpm) | `nfpm.yaml` | `*.deb`, `*.rpm` | Linux glibc `amd64`/`arm64` |

The musl archives and the Windows zip are published for direct install
and for the npm installer; none of the channels above packages them.

## Installing a rendered asset

The core release attaches the rendered `zio.rb`, `PKGBUILD`, and `zio.scm`
next to the archives they name:

- Homebrew: download `zio.rb`, then `brew install --formula ./zio.rb`.
- pacman: download `PKGBUILD`, then run `makepkg -si` in that directory.
- Guix: download `zio.scm`, then `guix install -f zio.scm`.

The formula/PKGBUILD/Guix file fetches the same release archive the
checksum was rendered from; changing either file by hand breaks that
pairing.

## Render-time substitution

The release renderer replaces every `{{KEY}}` using the published
artifacts' names, URLs, and checksums. Keys, per template:

- `homebrew/zio.rb.tmpl`: `VERSION`, `BASE_URL`,
  `SHA256_MACOS_AARCH64`, `SHA256_MACOS_X86_64`,
  `SHA256_LINUX_AARCH64`, `SHA256_LINUX_X86_64`. The URL is assembled as
  `{{BASE_URL}}/zio-{{VERSION}}-<target>.tar.gz`.
- `pacman/PKGBUILD.in`: `VERSION`, `URL`, `SHA256`, and `ARCHIVE_DIR`
  (the archive basename, used to unpack the tree).
- `guix/zio.scm.in`: `VERSION`, `URL`, `SHA256_HEX` (64 lowercase hex
  characters), and `ARCHIVE_DIR`.
- `nfpm.yaml`: no `{{...}}` placeholders. The job exports
  `ZIO_NFPM_VERSION`, `ZIO_NFPM_ARCH` and `ZIO_NFPM_STAGE`, and nfpm
  substitutes them while building each package.

A template is never a defaulted formula, PKGBUILD, or package: no
placeholder survives into a published asset. The renderer fails on any
leftover `{{...}}` instead of emitting a formula, PKGBUILD, or package
definition whose checksum or version is not the one the release
published.

## Scope: core only

These channels package the `zio` language distribution. `zio-lsp` and
`zio-mcp` are released on their own tag families, are not installed by
any template here, and must not be added to them: a language release
never carries or installs the tools.
