# Self-hosting the Zio tools

`zio-lsp` is now built by `zio` itself from [`toolchain/lsp/zio/main.zio`](../../toolchain/lsp/zio/main.zio): `tools/package.sh lsp -o <dir>` builds it with a bootstrap `zio` (compile the source to `.zioc`, append the payload), stages `bin/zio-lsp` plus `manifest.json`, and the staged binary passes `tools/lsp_probe.py` unweakened. `zio-mcp` is still a Rust bootstrap implementation (`toolchain/mcp`) and remains an independent `mcp-v*` artifact; [Releasing Zio](release.md) describes the split.

The LSP work closed the framing, span, formatter and output seams. The remaining blocker below is the harness surface MCP needs. A Zio MCP that does not pass `tools/mcp_live_test.mjs` unweakened is not shipped; the bootstrap binary remains the released artifact until it does.

## Remaining blocker

### Harness compile/diagnostics, budgets, capabilities and restricted runner

`harness::Session` carries `CompileResult` with `Diagnostic { message, span }`, `Budgets { fuel, max_duration, max_output_bytes, depth }`, `CapabilitySet` (including per-session virtual filesystems), pause/resume state and the restricted experiment runner (ADR-048). None of this is reachable from the language: there is no `compile` builtin, no budget enforcement primitive, no capability-set constructor, and no way to spawn the restricted runner from a language program. The MCP probe asserts the exact fifteen-tool surface, a capability-scoped session that can `spit`/`slurp` in its virtual filesystem, a fuel-budgeted runaway killed with a typed error, and the experiment tools; each of those is a harness behavior.

- Seam: builtins over `Session::compile` (diagnostics with spans), `Budgets`, `CapabilitySet`, and process/grant support for the restricted experiment runner. The experiment tool surface stays a host-isolation concern per ADR-048; it is not reimplemented in language code.
- Owner: zio-core harness — `langs/core/src/harness.rs`, with the runner binary owned by `contribs/native/host`.
- Unblocks: MCP `compile`, capability-scoped sessions, budget enforcement, and the experiment tools.

## Distribution boundary

The language distribution and the tools do not share an archive, a distribution tree, or an npm bin:

- Every archive is named `<component>-<version>-<target>.<ext>`: `component` is `zio`, `zio-lsp`, or `zio-mcp`, `version` is the release tag without its leading `v`, `target` is the Rust target triple, and `ext` is `tar.gz` on Unix and `zip` on Windows. A release also publishes `<archive>.sha256`, and extracting an archive produces a top directory named after the archive basename.
- The core archive (`zio`, the `v*` release) and the `@use-zio/zio` npm package carry `zio` only. The npm package publishes no `zio-lsp` shim, because a wrapper for a binary the package does not install would promise a server the install never verified.
- `zio-lsp` and `zio-mcp` are installed from their own `lsp-v*` and `mcp-v*` releases, one binary per archive. An editor that starts `zio-lsp`, or `zio lsp`, resolves the server from PATH.
- `.deb` and `.rpm` (through nfpm), the Homebrew, Guix, and pacman definitions, and the official registry packs are produced by the language release and install the core tree only. Their templates live in [`contribs/packaging/`](../../contribs/packaging); the release job renders them at publication time and is the only place version and checksum values are filled, so no template carrying a placeholder ships.

## What that means for shipping

- `zio-lsp` is Zio-built today: `toolchain/lsp/zio/main.zio` covers framing, document sync, symbols, definition, references, diagnostics and formatting, and the stripped release binary passes every `tools/lsp_probe.py` assertion. The bootstrap Rust server remains a source reference under `toolchain/lsp` and its contract tests still run, but it is not the shipped `lsp-v*` artifact.
- A Zio MCP server in degraded form (line-delimited JSON-RPC, `eval`, `doc`, cooperative cancel from existing builtins) is buildable today, but it fails `tools/mcp_live_test.mjs` on the exact tool list, capability sessions, fuel budgets and the experiment tools. It is not shipped as `zio-mcp`.
- The shipping rule is absolute: a Zio implementation replaces its bootstrap in the `lsp-v*` or `mcp-v*` release only when it passes the same probes with the same assertions on all seven native targets. Probes are not skipped, weakened, or excluded for a language implementation, and a tool that fails is not released. No `#[ignore]`, no narrowed assertions, no "known failure" allowances.
- Until the harness seam lands, `zio-mcp` remains the Rust bootstrap artifact, versioned by its own `mcp-v*` tag; no release claims it is Zio-built.

## World access proposal

[ADR-115](../design/adrs.org#adr-115) proposes sharing definition identity and authorized views across clients. Track three separate checks for [W3](roadmap.md#12-动态语言环境与-zioge-app).

1. Keep the exact fifteen-tool bootstrap probe and the LSP probe intact for the existing release contract. Record the negotiated version and offered tools for each run.
2. Exercise the six read-only operations specified by [ADR-048](../design/adrs.org#adr-048) with a separate capability-aware client. Compare visible definition IDs and revisions with the REPL. Require explicit negotiation for new live inspection operations. A documentation-only service must filter discovery and reject direct execution requests too.
3. Test a restricted experiment alongside a live service. Close or revoke the view during pagination and Trace delivery. Check that pending work cannot leak more data, cancellation addresses the right run, and reconnecting cannot repeat an execution. Test authenticated HTTP separately from stdio.

An optional Zioge App adapter does not change the release contents of `zio`, `zio-lsp` or `zio-mcp`. Packaging and file association need separate approval and platform evidence.
