# Zio Libraries (`libs/`)

Every package under `libs/` follows the uniform layout `<pkg>/{package.zio, src/, tests/}`:

## Built-in Standard Library (`libs/std/`)

Ships with the Zio runtime (`(kind :stdlib)`). Modules are loaded lazily on demand via partial `(require [std/<mod> ...])` and statically tree-shaken by `zio build` so only the reachable `require` closure enters application bundles.

| Module | Source | Purpose |
| --- | --- | --- |
| `std/io` | `libs/std/src/io.zio` | Effectful streaming IO (`IOStream`, `ExclusiveResource`, `with-open`, `with-file`, files, TCP, TLS). |
| `std/http` | `libs/std/src/http.zio` | Incremental streaming HTTP/1.1 client & server (`HTTPBody`, chunked transfer, TLS). |
| `std/json` | `libs/std/src/json.zio` | Pure Zio RFC 8259 JSON parser & serializer. |
| `std/proc` | `libs/std/src/proc.zio` | Authorized streaming subprocesses (`spawn-process`, stdout/stderr chunks, timeout/kill/reap). |
| `std/archive` | `libs/std/src/archive.zio` | Archive/compression effect protocol (`ZipPack`, `ZipUnpack`, `TarGzExtract`, `Sha256Digest`). |
| `std/test` | `libs/std/src/test.zio` | Native test framework (`deftest`, `expect*`, effect mocking). |
| `std/persistent` | `libs/std/src/persistent.zio` | Persistent immutable collection operations (`conj`, `pop`, `peek`, `merge`, `contains?`, `disj`). |
| `std/pipeline` | `libs/std/src/pipeline.zio` | Zero-engine S-expression data pipeline DSL macro. |
| `std/shape/cl` | `libs/std/src/shape/cl.zio` | Common Lisp compatibility shape (`dolist`, `prog1`, `prog2`, `ignore-errors`, `eq`/`eql`/`equal`/`equalp`). |
| `std/shape/scheme` | `libs/std/src/shape/scheme.zio` | Scheme compatibility shape (`eqv?`, `equal?`). |

## Official Independent Packages (Monorepo Transition)

These packages live in the monorepo under `libs/` for development and are declared with full-domain Git identities in `package.zio`. They are **not** bundled into core `zio` release archives and are planned to move to standalone repositories under `github.com/use-zio/*`.

| Package | Full ID | Modules | Purpose |
| --- | --- | --- | --- |
| `zdb` | `github.com/use-zio/zio/libs/zdb` | `zdb/datalog`, `zdb/entity`, `zdb/orm`, `zdb/adapters/{sqlite,postgres}` | Unified Datalog query engine, ZOS entity model, and multi-adapter ORM protocol. |
| `rill` | `github.com/use-zio/zio/libs/rill` | `rill/cli` | Declarative CLI argument parsing and subcommand dispatch. |
| `numa` | `github.com/use-zio/zio/libs/numa` | `numa/numeric`, `numa/vector`, `numa/tensor` | Numeric utilities, dense vectors, and tensor helpers. |
| `interop` | `github.com/use-zio/zio/libs/interop` | `interop/js` | JavaScript and foreign-engine interoperability helpers. |
