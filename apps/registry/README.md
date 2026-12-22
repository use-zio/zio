# Zio Registry (`apps/registry`)

Read-only, GitHub-backed package directory and documentation discovery service for the Zio ecosystem (monorepo transition; planned to move to standalone `github.com/use-zio/registry` alongside `rill`, `numa`, `interop`, and `zdb`).

## Principles

- **Discovery decoupled from installation**: `zio pkg add` fetches directly from full-domain Git sources and locks immutable `commit` + `tree-sha256` in `zio.lock`. Registry downtime never blocks builds or installs.
- **Zero upload / zero archive storage (Phase 1)**: Entries in `packages.zio` reference public full-domain Git coordinates.

## Routes

- `GET /` — Package directory and search (`?q=...`)
- `GET /pkg/<host>/<owner>/<repo>[/<subdir>]` — Package detail page with copy-paste `(dep ...)` and `(require ...)` snippets
- `GET /api/index.zio` — Canonical read-only Zio package index (`zio pkg search` source)
- `GET /api/search?q=<kw>` — Keyword search over indexed packages
