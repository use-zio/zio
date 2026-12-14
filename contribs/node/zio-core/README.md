# @lszio/zio-core

The Zio language engine compiled to WebAssembly — bytecode VM, macros,
ZOS objects and the self-hosting compiler frontend, for browser and Node
embedding. The native CLI runs the same core, but the WASM package is a
separate host surface: it exposes a session API, not the native host
(file access, processes, QuickJS bindings). Capability status is tracked
in the [feature matrix](https://github.com/use-zio/zio/blob/main/docs/plan/feature-matrix.md),
which is the authority on what runs where.

The release workflow builds the npm package from the matching Zio tag.

## Install

```sh
npm install @lszio/zio-core
```

Pin a published version with `@lszio/zio-core@<version>`. The `alpha` channel is used for tagged prereleases. See the [release guide](https://github.com/use-zio/zio/blob/main/docs/plan/release.md) for publication status.

## Node (>= 18)

```js
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import init, { ZioSession } from '@lszio/zio-core';

// The web-target glue fetches by URL; in Node, pass the module bytes.
const require = createRequire(import.meta.url);
await init({ module_or_path: readFileSync(
  require.resolve('@lszio/zio-core/zio_core.wasm')) });

const session = new ZioSession();
session.eval('(defun sq (x) (* x x)) (sq 7)'); // => "49"
```

## Browser

```js
import init, { ZioSession } from '@lszio/zio-core';
await init(); // fetches zio_core.wasm next to the glue
const session = new ZioSession();
```

The `.wasm` file is a static asset: in a bundler build, make sure
`zio_core.wasm` is emitted and served alongside the JS (or load it
from your own URL via `init({ module_or_path })`), with an
`application/wasm` MIME type so `WebAssembly.instantiateStreaming` works.

## Sessions and errors

- `ZioSession` is one persistent Env + EvalContext across calls:
  top-level definitions survive between `eval` calls on the same session.
  The module-level `eval_zio` export is a single-shot eval with a fresh
  environment each call — use `ZioSession` when state must persist.
- `eval` returns the last value's representation as a string; on failure
  it returns an `Error: ...` string rather than throwing. Check the
  return value's prefix.
- `ZioSession.run_bundle(payload)` runs a bundle emitted by
  `zio build` against the session's authority.

See the [Zio repository](https://github.com/use-zio/zio) for the language
reference and the landing-page playground that uses this exact bundle.

## Build provenance

The package carries `build-info.json`: the identity of the build that
produced this artifact.

```json
{
  "name": "zio",
  "version": "0.6.0",
  "commit": "40-hex, or \"dev\" when unknown",
  "ref": "branch or tag, or \"dev\" when unknown",
  "build_time": "2026-11-17T07:30:00Z",
  "target": "macos-arm64",
  "profile": "release",
  "dirty": true
}
```

The shape is the one the documentation site uses too, and the one
`zio version --json` prints, so a single reader parses all three. Two rules
hold: a fact the build cannot know stays the placeholder string `"dev"`
(rather than being invented or reported as `false`), and the build time
comes from the pipeline stamp (`ZIO_BUILD_TIME`), then `SOURCE_DATE_EPOCH`,
then the commit's own timestamp — only the wall clock, as a last resort,
differs between two builds of the same tree. The commit time is taken as
Unix seconds and converted to UTC, so the value is always `...Z` and never
carries a committer-timezone offset.

Regenerate it from a checkout with:

```sh
node contribs/node/zio-core/scripts/build-info.mjs
```

The script path is `contribs/node/zio-core/scripts/build-info.mjs`; it may be
run from any working directory (the repository root and the output path are
derived from the script's own location), and it writes
`contribs/node/zio-core/build-info.json` in place. `ZIO_BUILD_COMMIT`,
`ZIO_BUILD_REF`, `ZIO_BUILD_TIME`, `ZIO_BUILD_TARGET`, `ZIO_BUILD_PROFILE`,
`ZIO_BUILD_DIRTY` and `SOURCE_DATE_EPOCH` are honoured when the pipeline
sets them.

The file is committed, so the package's `files` list always points at
something that exists; the release flow regenerates it before publishing.
