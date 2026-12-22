# Zio Toolchain (`toolchain/`)

All Rust and Zio developer/build/packaging tooling lives under `toolchain/`, strictly separated from the language kernel (`langs/core`, `langs/wasi`):

| Directory | Crate / Package | Purpose |
| --- | --- | --- |
| `toolchain/cli/` | `zio-lang` (`zio`) | CLI entry point, REPL, script runner, `zio build`, `zio test`, `zio fmt`, `zio pkg`. |
| `toolchain/zioge/` | `zio-zioge` | `.zioge` image container packaging, manifest orchestration, deployment bindings. |
| `toolchain/lsp/` | `zio-lsp` + `zio/main.zio` | Language server (diagnostics, symbols, navigation, completion; no eval of edited source). |
| `toolchain/mcp/` | `zio-mcp` | Stdio JSON-RPC execution service (bounded experiment runner). |
| `toolchain/pkg/` | `github.com/use-zio/zio/toolchain/pkg` | Pure-Zio `package.zio` manifest validator (`src/manifest.zio`). |
| `toolchain/plugins/` | `github.com/use-zio/zio/toolchain/plugins` | NDJSON subprocess worker orchestration plugin (`src/procs.zio` over `std/io` & `std/proc`). |
