# C embedding SDK (ADR-094)

`zio-c-embed` publishes `include/zio.h` and `lib/libzio_embed.a`: a
thread-affine session over `.zioc` artifacts with ABI negotiation,
structured errors, synchronous host callbacks and explicit ownership.

The crate is the `zio_embed` Rust library (`rlib`) plus the C `staticlib`
and `cdylib`; `lib name = "zio_embed"`, so cargo writes `libzio_embed.*`.

## Build and test

```sh
cargo build -p zio-c-embed          # rlib + staticlib + cdylib
cargo test -p zio-c-embed           # builds a .zioc, compiles main.c with cc, runs it
bash tools/build.sh c-embed         # library only; prints the cargo artifact path
bash tools/package.sh c-embed -o /tmp/zio-c-embed-pkg
```

`tools/package.sh c-embed -o DIR` stages exactly:

```
DIR/include/zio.h
DIR/lib/libzio_embed.a
DIR/examples/host.c
DIR/examples/demo.zio
DIR/manifest.json
```

`examples/` holds the external host program and the module it loads, so
a consumer who downloaded only the SDK archive can compile, link and run
a C host.

## Run the example by hand

The example calls `add`, round-trips UTF-8/bytes/BigInt, drives a host
callback, proves two sessions are isolated, refuses a foreign-thread call,
rejects a truncated result struct, exhausts a fuel budget, checks that
`host/exit` cannot terminate the host and closes twice.

```sh
# 1. Compile the demo module to a portable artifact.
cargo run -p zio-lang -- compile examples/c-embed/demo.zio -o /tmp/demo.zioc

# 2. Build the SDK.
cargo build -p zio-c-embed

# 3. Compile the C program against the header and the static library.
cc -std=c11 -Wall -Wextra \
  -I contribs/native/c-embed/include \
  examples/c-embed/main.c \
  target/debug/libzio_embed.a \
  -lpthread -ldl -lm \
  -o /tmp/embed-demo

# 4. Run it.
/tmp/embed-demo /tmp/demo.zioc
```

With `CARGO_TARGET_DIR` set, link against
`$CARGO_TARGET_DIR/debug/libzio_embed.a` instead.

The packaged tree works the same way:

```sh
cc -std=c11 -I /tmp/zio-c-embed-pkg/include examples/c-embed/main.c \
  /tmp/zio-c-embed-pkg/lib/libzio_embed.a -lpthread -ldl -lm -o /tmp/embed-demo
```

## The release probe

`contribs/native/c-embed/probe/host.c` is the external host the release
runs: it compiles and links against the unpacked SDK archive alone and
checks the published ABI end to end — the version query, the refusal of
an incompatible caller, an unknown grant bit, the load, a failed load
that commits nothing, calls and their structured errors, the
size-negotiated result, the default zero-grant session, two isolated
sessions, the foreign-thread refusal, the idempotent release and the
idempotent close.

```sh
# The tree the SDK archive unpacks to.
bash tools/c-embed-probe.sh <sdk-tree> <artifact.zioc>

# The released archives themselves: the SDK archive and the language
# archive of the same version and target.
bash tools/c-embed-archive-probe.sh <sdk-archive.tar.gz|zip> <cli-archive.tar.gz|zip>
```

The archive probe refuses archives whose manifests disagree on version
or target: a host that links an SDK built for another target is a
cross-target mix, not a release check.

## ABI notes

- `ZIO_EMBED_ABI_MAJOR` changes on a breaking layout, symbol or semantic
  change; the runtime refuses a mismatched major. `ZIO_EMBED_ABI_MINOR`
  only grows, and callers negotiate fields with `struct_size`. The options
  struct and both result structs are size-negotiated: zero-initialise and
  set `struct_size = sizeof(struct)`; a result capacity below the ABI-0.1
  prefix is refused with `ZIO_ERR_INVALID_ARGUMENT`.
- The ABI is same-target: pointer/`size_t` width, endianness and the C
  calling convention are the host's; there is no cross-architecture
  marshalling.
- Capability bits are the runtime's `CapabilitySet` bits
  (`ZIO_CAP_FILE_READ` = bit 0 … `ZIO_CAP_EXIT` = bit 7). A session starts
  with no grants; unknown bits are refused at open. `ZIO_CAP_EXIT` arms the
  CLI launcher's `(host/exit n)` only: an embedded session has no such
  binding, so an exit attempt is a typed error and never ends the host.
- `tests/abi-baseline/zio.h` is a frozen copy of the published header: the
  test compiles the example against it while linking the current library.
  Do not update it when the header changes — that is the compatibility
  smoke.
