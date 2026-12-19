# `examples/interop/py-pandas` — Python Batch Aggregation Reference

Demonstrates how to invoke `pandas` from Zio strictly at **Layer 3** through
the launcher-granted Python NDJSON sidecar (`py-bridge`).

## Run (Authorized App Mode)

```bash
ZIO_APP_ENTRY=main zio --app examples/interop/py-pandas/aggregate.zio \
  --app-root "$PWD/examples/interop/py-pandas" \
  --app-py-python /usr/bin/python3 \
  --app-py-bridge "$PWD/contribs/python/bridge.py"
```

Expected output:

```text
eng: 150
ops: 50
sales: 100
```

## Verify Fail-Closed Denial (Unauthorized Script Mode)

Running the same file as a plain script without launcher grants fails closed
because `py/start` is never exposed without explicit `--app-py-python` +
`--app-py-bridge`:

```bash
zio examples/interop/py-pandas/aggregate.zio
```

## Architecture (Four FFI Red Lines)

1. **Explicit Capability Grant**: Requires both `--app-py-python` and
   `--app-py-bridge` on the launcher; partial or missing grants fail closed.
2. **Coarse-Grained Columnar/CSV Crossing**: A single CSV batch crosses into
   Python and a single aggregated map crosses back (no per-row IPC).
3. **Continuation Barrier**: Sidecar RPC frames cannot capture or resume Zio
   delimited continuations.
4. **Deterministic Handle Release**: `py-groupby-sum` wraps the sidecar
   session in `unwind-protect` so `(py/close)` always terminates and reaps the
   child process.
