# Zio Feature Matrix

This is the authoritative implementation-status table for public Zio
documentation. Repository counts are generated in [Project Status](../status.md),
and the reproducible AST evaluator measurement is documented in the
[AST Evaluator Baseline](../../../benchmarks/history/README.md).

The current layout contract is the [language-first plan](plans/2026-10-07-language-first-layout.md) and [architecture](../../design/zio-architecture.org).
Zio libraries live in `libs/`; the built-in set is Numa, Rill plus the JS interop wrapper — domain-neutral vocabulary only (the 2026-11-09 [package layering review](2026-11-09-package-layering-review.md)). The agent orchestration stack (loom packages, app, native transport adapter) is an independent repository, [use-zio/loom](https://github.com/use-zio/loom), same pattern as Groiz; its feature evidence lives there.
Groiz is an independent project ([use-zio/groiz](https://github.com/use-zio/groiz)) and does not live in this repository; neither its business code nor its landing page is carried here. `apps/site/` hosts language introduction/docs/playground. The structural cutover adds no new runtime capability, self-hosted compiler, Tree-sitter or LSP evidence; post-move runtime verification is separate from the historical checks below. The ordinary language CLI does not expose `--llm-replay`.

The current language/toolchain goals and execution order are the
[2026-10-11 design](specs/2026-10-11-zio-language-toolchain-design.md)
and [work-package plan](plans/2026-10-11-zio-language-toolchain.md).
The old structural cutover statement above describes that migration only:
the current tree now contains a bytecode runtime, Zio compiler, self-hosting
checks, LSP and Tree-sitter resources. L00–L02 provide AST, explicit VM and
Zio metacircular contracts, native/portable-artifact smoke and rebuilt WASM
smoke; see the [language reference](../../book/language-reference.org). L02 verifies
first-stage portable compiler self-hosting. Runtime images (M00–M02),
independent native/browser/WASI application export (A00–A02) and the native JS
engine (J00) are no longer mere targets — each is a verified work package with a
dated acceptance record in the work-package table below. Still separate targets:
J01 execution-parity, the generic engine adapter, Rust/JS-profile/Python/Go adapters and `inline`/tagged source blocks (R00/E00, ZIO-027/028/029), and the
complete one-install distribution (D00/D01).

The accepted [distribution/embedding/target direction](specs/2026-10-20-zio-distribution-targets-embedding.md)
adds fewer public packages, Rust/JS embedding, host-module outputs and desktop/
edge/MCU targets (ZIO-030–034). Adoption is not backend/platform delivery.
One public Rust integration/bootstrap package (name unchosen), two npm packages
`@zio-lang/zio-cli` / `@zio-lang/zio-core`, and same-version GitHub full developer
distributions plus a WASM subset are targets. Current publication remains six
crates and `@lszio/zio` / `@lszio/zio-core`; no registry migration happened here.
The public WASM artifact is `zio_core.wasm`; wasm-bindgen's default
`zio_core_bg.wasm` naming is renamed to the public name at build time
(issue #33, breaking — no legacy alias). No checkout-only facade with private
path dependencies satisfies the Rust package acceptance; internal crates need
not collapse.

Status meanings:

- **Stable**: covered by the referenced unit or executable-example contract.
- **Experimental**: runnable, but its API and behavior may change.
- **Demo**: loads and runs, but demonstrates a data shape only — the named
  capability is not implemented.
- **Planned**: represented only by a placeholder, example data, specification,
  or roadmap; it is not an implemented capability.

The current published language/toolchain preview is [v0.2.2 alpha](https://github.com/use-zio/zio/releases/tag/v0.2.2)
(2026-10-17), tagged at `4277ae8b8897e430ced0be34efb63f1e4a4b97b2`.
Both npm packages use `alpha=0.2.2`; stable `latest` remains `0.2.1`.
The table's **Stable** label describes a covered capability contract, not a
stable release channel or a promise that all APIs/formats are frozen.
Release scope, actual artifact checks and the archive-manifest metadata
correction (`c271900`) are recorded in [release.md](../release.md).

## Historical evidence baseline

Evidence baseline recorded 2026-10-16 against HEAD
`acdbd48cca70cac6301172442a101a61623b8134` (workspace 0.2.1), branch
`feat/paca-m1-query`, with pre-existing uncommitted README/blog/design documents.
The historical records below describe their original acceptance, not an
unmodified release checkout.

- **Acceptance below is historical.** A row's date/version is the work-package
  acceptance record from the [toolchain plan](plans/2026-10-11-zio-language-toolchain.md);
  source presence and unit tests prove a contract exists, not that it passes
  today. The documentation audit checked source paths and historical anchors.
  Current CLI smoke observations are recorded separately below; they do not
  imply a full test suite, browser, WASI or clean-install revalidation.
- Status vocabulary: **Stable/Experimental/Demo/Planned** as defined above;
  **historically accepted** = the row anchors a dated work-package record;
  **partially implemented** = the row mixes delivered and target parts (e.g.
  A01, J00 with J01 pending); **undecided design** = a proposal not yet adopted
  (the task requirements and [ecosystem review](language-ecosystem-review.md)
  recommendations).
- **Outstanding rechecks are named below** — notably A02's pinned wasmtime run,
  clean developer-install resource closure and long-session lifecycle. A01's
  real-browser DOM acceptance was completed 2026-11-16: real Chromium drove the
  five site surfaces (see the A01 row). Current-run observations remain
  separately qualified.

## Capability contracts

| Area | Status | Evidence |
| --- | --- | --- |
| Reader and syntax expansion | Stable | reader unit tests |
| `eval` primitive (code-as-data evaluation) | Experimental | [`langs/core/src/builtins/macroexpand.rs`](../../../langs/core/src/builtins/macroexpand.rs) — evaluates in the global environment (CL-style); required by the learner's homoiconic loop |
| AST evaluator and closures | Stable | core evaluator tests |
| Structured query and human-readable help | Experimental / ZIO-004 native smoke verified | [`query.rs`](../../../langs/core/src/builtins/query.rs), [`query_metadata.rs`](../../../langs/core/src/builtins/query_metadata.rs): shared describe/help/apropos/module-exports/capabilities; live binding/native identity, exact registered source revisions, source-comment examples, no target/example/module-loader execution. [`query_contract.rs`](../../../langs/core/tests/query_contract.rs): 11 passing behavior contracts, including AST/meta/explicit VM, portable-source provenance and metadata boundaries. Actual CLI script and interactive REPL exercised via [`query.zio`](../../../examples/toolchain/query.zio); remote restart remains false. See [query contract](design/ai-language-interaction.md#4-查询合同-v1zio-003). |
| Numeric comparison and arithmetic | Stable | [`langs/core/tests/runtime_contract.rs`](../../../langs/core/tests/runtime_contract.rs) — `Int`/`Int` compares exactly (no f64 widening, so `(< 9007199254740993 9007199254740994)` is true); mixed `Int`/`Float` compares without converting the integer, with both operand orders and exact `-2^63` equality covered across `<`, `>`, `<=`, `>=`; non-finite operands are refused rather than ordered; integer division still truncates; scalar `sqrt` takes one finite non-negative number and returns a Float |
| Shared runtime assembly (`bootstrap`) | Experimental | [`langs/core/src/bootstrap.rs`](../../../langs/core/src/bootstrap.rs) — `language_context` / `eval_source` are the single assembly path for CLI, compiler front end, and generated-candidate execution; stdlib load failure returns `Err` instead of a warning; `require` resolves only inside explicitly granted `ModuleRoots` and refuses a symlink out of a root; a nested module registers its source in the caller's SourceMap, so its errors name its own file ([`langs/core/tests/runtime_contract.rs`](../../../langs/core/tests/runtime_contract.rs)) |
| Execution observer (opt-in port on the evaluator) | Experimental | [`langs/core/src/observer.rs`](../../../langs/core/src/observer.rs) — reports branches taken, calls made, macro expansions performed, and errors raised, each with the span it happened at. **Off costs nothing**: the payload is not constructed, the string is not built, the counter is not touched, and the observed and unobserved runs produce identical values and errors (measured, not asserted — 9 payloads with an observer, 0 without). A program that *prints* the word "trace" produces no events: only the evaluator can write one ([`langs/core/tests/observer_contract.rs`](../../../langs/core/tests/observer_contract.rs), 10 contracts). **Teaching port**: a second consumer with a second contract — `TeachingCall`/`TeachingReturn` carry argument renderings under explicit caps (`TEACH_MAX_ARGS`/`TEACH_ARG_CHARS`/`TEACH_RENDER_DEPTH`, truncation marked, never the evidence port's payload); `TailCall`/`Return` emit on both the interpreter and the VM paths; the host side arms it only on the `LOOM_TEACH_MODULES` launcher grant (`contribs/native/host/src/teach.rs`, 2000-event ring with an honest drop count) served through `host/trace-since` with the grove `/api/events` cursor contract |
| Source-preserving syntax bridge (`SyntaxNode`) | Experimental | [`langs/core/src/syntax.rs`](../../../langs/core/src/syntax.rs) — tagged `kind`/`value`/`children`/`span`/`origin` map; `Source`/`Quoted`/`Generated`/`MacroCall` stay distinct; a value that is not a node (or lies about its shape) is refused rather than converted |
| Set literal `#{…}` (map-backed `set`) | Experimental | the reader expands `#{a b c}` to `(set a b c)` and the bootstrap stdlib provides the map-backed `set` (`langs/core/assets/std/core.zio`); dedup and membership covered in [`langs/core/tests/runtime_contract.rs`](../../../langs/core/tests/runtime_contract.rs); set operations (`conj`/`disj`/`merge`) live in [`libs/std/persistent.zio`](../../../libs/std/persistent.zio) |
| Quasiquote `` ` `` / unquote `,` / unquote-splicing `,@` (ADR-052) | Experimental | reader dispatch wraps to `(quasiquote …)`/`(unquote …)`/`(unquote-splicing …)` ([`langs/core/src/reader/reader.rs`](../../../langs/core/src/reader/reader.rs)); the evaluator walks the template with depth tracking — `,` evaluates at depth 1, `,@` splices a list/vector, nested backquotes protect their own unquotes, and bare `,`/`,@` outside a template is refused ([`langs/core/src/special/data.rs`](../../../langs/core/src/special/data.rs), contracts in [`langs/core/tests/runtime_contract.rs`](../../../langs/core/tests/runtime_contract.rs)); the retired `~`/`~@` spellings are ordinary symbol characters now; [`examples/macros.zio`](../../../examples/macros.zio) templates use it |

| Dotted pairs / true cons algebra (ADR-053) | Experimental | `Value::List(Arc<Vector>, Option<Box<Value>>)` — spine + improper tail with normalization invariants (Nil tail strips, List tail flattens, empty spine is `Nil`: CL `'()` = nil); reader `(a . b)` with a typed dot-state machine (`(a . b c)`/`(. b)`/`[a . b]` refused), form-position typed refusal, quasiquote tail unquote; `cons` over any object, `cdr` of a one-spine dotted returns the tail itself; `length`/`append`/`member` (CL tail-returning)/`list*`/`mapcar` natives; dotted args flatten through `apply`; contracts in `langs/core/tests/cl_pair_contract.rs` |
| Numeric tower: rationals and complexes (ADR-053) | Experimental | `Value::Rational(Arc<Ratio<BigInt>>)` (reduced, positive denominator, integers absorbed — `4/2` is `2`) and `Value::Complex(Arc<(Value, Value)>)` (parts same exactness class, exact-zero imag stripped); reader literals `1/2` (zero denominator refused) and `#C(a b)`; exact division `(/ 3 2)` → `3/2` (breaking flip), `=` cross-type via exact binary float expansion, `abs`/`sqrt` exact on perfect squares (`(sqrt -1)` → `#c(0 1)`); `mod` floor semantics + `rem` truncated (breaking flip on `mod`), `floor`/`ceiling`/`truncate`/`round` single-value natives over all reals; contracts in `langs/core/tests/numeric_tower_contract.rs` |
| REPL history variables (ADR-053) | Experimental | Lisp-1-safe spellings `*1`/`*2`/`*3` (shift on success only) + `*e` (last error message), slots start nil; CLI `run_repl` and wasm `ZioSession::eval_repl_capture` (REPL dock only — doc blocks keep plain capture); contract in `langs/cli/tests/repl_history_contract.rs` |
| CL alias layer (ADR-053) | Experimental | natives: `eq`/`eql` (same-type numeric equality)/`equal`/`equalp` (deep + cross-type numeric + case-insensitive strings), `1+`, `string-upcase`, `truncate`, `rational?`/`complex?`; metadata-annotated, 中文 doc per libdoc-convention |
| Core macros and stdlib | Stable | [`examples/macros.zio` contract](../../../examples/macros.zio); ADR-035 high-priority surface — natives `abs`/`min`/`max` (checked overflow, variadic ≥1, mixed int/float by the shared ordering), `not=`, `gensym` (optional prefix, default `G__`, process-unique counter), `now-ms`/`monotonic-ms`, `number->string` (base 2..=36)/`string->number` (parse failure is a typed refusal) in [`langs/core/src/builtins/numeric.rs`](../../../langs/core/src/builtins/numeric.rs) plus new [`symbols.rs`](../../../langs/core/src/builtins/symbols.rs)/[`time.rs`](../../../langs/core/src/builtins/time.rs); stdlib `when`/`unless` (macros, untaken branch returns nil), `every?`/`some` (empty coll → true/nil), `reverse` (any sequence → new vector), `merge`/`update`/`update-in`/`contains?` (Clojure-aligned but strict: non-map/missing-key/unsupported-type are typed refusals, ADR-035) and `format` (`{}` positional, `{{`/`}}` escapes, count mismatch refused) in [`langs/core/assets/std/core.zio`](../../../langs/core/assets/std/core.zio); ADR-036 medium-priority surface — natives `hash-map` (odd k/v count refused), `apply` (mixed `(apply f arg ... coll)`; `(apply f coll)` unchanged), `sort` (comparator optional, default `<` ascending, stable), the i64 `bit-and`/`bit-or`/`bit-xor`/`bit-not`/`bit-shift-left`/`bit-shift-right` set (shift amount must be 0..=63) and `rand`/`rand-int` (bound ≤ 0 refused) in `numeric.rs`/`collections.rs`; stdlib `zip` (shortest coll wins), `concat` (one level into a new vector), `flatten` (nested sequences spliced, nil elements skipped), `partition` (short tail kept, n must be a positive integer), `group-by`, `frequencies`, `interpose`, and the scalar-order `char<?`/`char<=?`/`char>?`/`char>=?` in core.zio; macros `case` (`=` comparisons over data test values, `(else ...)` default clause like `cond`, not a compile-time jump table), `letfn` (let-bound fn values), `as->`, `cond->`/`cond->>` (falsy test skips only its own step) and `dotimes` (loop/recur expansion) — all pinned by the existence/semantics/typed-rejection contract [`langs/core/tests/stdlib_surface_contract.rs`](../../../langs/core/tests/stdlib_surface_contract.rs), whose macro cases also execute through the compiled VM path |
| ZOS classes and generic dispatch subset | Experimental | [`examples/zos-concept.zio` contract](../../../examples/zos-concept.zio) |
| Persistent collection library | Experimental | [`libs/std/persistent.zio`](../../../libs/std/persistent.zio) — all functions runnable; map iteration order is undefined |
| Datalog storage (create-db, transact) | Experimental | [`libs/std/datalog.zio`](../../../libs/std/datalog.zio) — tx-data must be a list of lists |
| Datalog query evaluator | Experimental | [`libs/std/datalog.zio`](../../../libs/std/datalog.zio) — conjunctive triple unification with joins, `_` wildcards, repeated-variable and nil unification, `:in` scalar inputs, distinct projection in datom/input order; rules, predicates, aggregates and negation are refused, not silently ignored ([`langs/cli/tests/libs/datalog.zio`](../../../langs/cli/tests/libs/datalog.zio)) |
| Protocol system (`defprotocol`/`extend-type`) | Experimental | [`libs/std/protocol.zio`](../../../libs/std/protocol.zio) — dispatches via ZOS generic functions |
| Entity model (`defentity`/`make-entity`) | Experimental | [`libs/std/entity.zio`](../../../libs/std/entity.zio) — ids are process-unique counter strings; globally unique identity awaits a core primitive |
| Agent orchestration stack (Loom) | Separated 2026-11-09 | [use-zio/loom](https://github.com/use-zio/loom) — the `libs/loom` packages (agent loop, session/candidate contracts, ACP, proposer, ui), the `apps/loom` chat/run/serve app, and the `contribs/native/loom` transport adapter (`ModelHost`/budgets/replay/HTTP, [ADR-016](../../design/adrs.org)/[ADR-019](../../design/adrs.org)) moved out as an independent repository, same pattern as Groiz; require names (`:libs.loom.*`) and the dotted-path layout are unchanged, and the historical contracts ([2026-10-31 agent framework](specs/2026-10-31-loom-agent-framework.md), [agent UI rendering](specs/2026-10-31-agent-ui-rendering.md)) stay in this repository's history |
| Threading macros (`->`/`->>`) | Stable | [`langs/core/assets/std/core.zio`](../../../langs/core/assets/std/core.zio) — first/last-argument threading over any value (ZOS objects, maps, JS handles, functions); zero runtime semantics, expansion-time construction; contracts in [`langs/core/tests/runtime_contract.rs`](../../../langs/core/tests/runtime_contract.rs); chaining design is [ADR-020](../../design/adrs.org) |
| First-class JS values + dotted `js/*` calls | Experimental | [`langs/core/src/wasm.rs`](../../../langs/core/src/wasm.rs) — wasm-only; `js/eval` maps primitives to Zio values and wraps remaining JS values as opaque `#<js-object>` ZOS objects with unique identity, chainable via `->`; dotted `js/<global.path>` symbols (`(js/console.log "x")`, `(js/Math.max 1 2)`) resolve against globalThis with `this` bound to the parent; composite Zio data deep-converts to plain JS data via JSON rules while ZOS objects are refused at the boundary; verified in-browser against the real DOM and global functions |
| Concurrent primitives (`future-call`, `chan`) | Experimental — synchronous placeholder | [ADR-012](../../design/adrs.org): nothing spawns a thread; `future-call` evaluates eagerly. Real concurrency is a deferred decision |
| Module system (`module`/`export`/`require`, `ns/name`, `:as`, `:refer`) | Experimental | [`langs/cli/tests/modules.rs`](../../../langs/cli/tests/modules.rs) — exports enforced on refer and qualified access; file modules resolve inside granted roots (`--lib-dir`, `ZIO_PATH`, script dir, cwd — assembled by the CLI, never read by core) |
| File I/O through IoHost (`load`/`slurp`/`spit`/`file-exists?`) | Experimental | [ADR-011](../../design/adrs.org); `BufferIoHost` offers an in-memory FS for tests/sandboxes |
| WASM build + landing-page REPL | Experimental | [`langs/core/src/wasm.rs`](../../../langs/core/src/wasm.rs), [`apps/site/src/pages/index.astro`](../../../apps/site/src/pages/index.astro), [`apps/site/src/lib/engine.ts`](../../../apps/site/src/lib/engine.ts) |
| Bytecode runtime and Zio compiler | Experimental | [`langs/core/tests/toolchain_contract.rs`](../../../langs/core/tests/toolchain_contract.rs): 29 AST/explicit-VM/Zio-meta and source contracts. [`self_hosting.rs`](../../../langs/core/tests/self_hosting.rs): 4 contracts, including complete frontend installation, Stage 1/2/3 canonical byte equality, known answers and malformed artifacts. [`bytecode.rs`](../../../langs/core/src/bytecode.rs) preserves source revisions across serialization. Portable modules are not runtime images. |
| Optimizing ZIR, JIT and direct machine-code code generation | Planned | Separate from the existing bytecode runtime and first-stage bytecode/runtime application packaging; see the [current design](specs/2026-10-11-zio-language-toolchain-design.md). |
| Zio metacircular reader/evaluator/expander | Experimental | [`langs/core/assets/interpreter/reader.zio`](../../../langs/core/assets/interpreter/reader.zio), [`evaluator.zio`](../../../langs/core/assets/interpreter/evaluator.zio), [`expand.zio`](../../../langs/core/assets/interpreter/expand.zio); explicit `zio-meta-read` / `zio-meta-eval` entries with unchanged default executor. [`langs/core/tests/meta_interpreter_contract.rs`](../../../langs/core/tests/meta_interpreter_contract.rs) has 17 contracts for Unicode/source revisions, callbacks without target Stage 0 eval, recursion, macro semantics, module authorization and synchronous future/chan/ZOS behavior. [`syntax_atom_contract.rs`](../../../langs/core/tests/syntax_atom_contract.rs) covers strict syntax atoms and registered UTF-8 byte spans. [Language reference](../../book/language-reference.org) records runtime evidence and limits. |
| Complete first-stage compiler self-hosting | Experimental / L02 verified (accepted 2026-10-11) | Zio reader/expander/evaluator plus [`analyze.zio`](../../../langs/core/assets/compiler/analyze.zio) and compiler build byte-identical Stage 1/2/3 artifacts in fresh contexts. Actual `self-build --verify` confirms compiled entries, sum=10 and closure=15; omitted helpers cannot fall back to Stage0. Rust bootstrap/VM remain; no Rust-free or full-distribution claim. |
| Runtime images | Experimental / M00–M02 verified (accepted 2026-10-11–12) | [`langs/core/src/image/`](../../../langs/core/src/image): wire format with bounded validation, identity interning, save of explicit roots with parent chains and the module table, two-pass restore committing into a fresh context. `zio image save/inspect/run` and `zio compile -o` in [`langs/cli/src/commands.rs`](../../../langs/cli/src/commands.rs); restore runs under host grants (root-limited I/O), outside the source tree. The 0.7 zioge campaign extends this: `.zioge` ZIP containers (deterministic, digested), `zio image check/prepare/run --bindings`, restore hooks and legacy conversion (see the zioge sections below). [`image_contract.rs`](../../../langs/core/tests/image_contract.rs): 23 contracts; [`tools/smoke-toolchain-artifacts.sh`](../../../tools/smoke-toolchain-artifacts.sh) proves cross-process save/inspect/run, canary refusal and granted file access. Bundled applications (A00–A02) are separate targets. |
| Execution harness | Experimental / partial ZIO-008; timeout regression corrected 2026-10-17; recursion depth budgeted 2026-10-26 | [`langs/core/src/harness.rs`](../../../langs/core/src/harness.rs): immutable session capabilities; compile/eval/image restore use the existing runtime. Eval captures bounded output (`OutputTruncated` event), enforces typed file capability denial and fuel. `max_duration` interrupts evaluator work at shared fuel checkpoints even with unlimited fuel, then returns typed `TimedOut`; trusted context bootstrap is excluded. The cancel token is polled at the same checkpoint, so a concurrent caller stops an in-flight unbounded tail-recursive eval and receives typed `Cancelled`; the session stays usable. Recursion is a budget too: sessions arm `DEFAULT_RUN_DEPTH` (100 000 interpreted call frames) unless `Budgets.depth` names one (`Some(0)` = explicit lift); the evaluator charges one unit per interpreted `apply` frame and refuses past the ceiling with a structured `depth ceiling` error — a runaway `(defn s [n] (+ 1 (s n)))` no longer aborts the process the way it still did on 2026-10-25 with step/deadline armed. The native stack grows on demand (`stacker` segments, non-wasm), so legitimate depth below the ceiling completes on a default thread; the reader refuses source nesting past 4 096 with `NestingTooDeep`. Tail loops consume no depth. Calls that never return to a checkpoint still require process isolation. [Contract](specs/2026-10-16-zio-execution-harness-contract.md); [`harness_contract.rs`](../../../langs/core/tests/harness_contract.rs): 16 contracts, including in-flight cancellation and infinite-recursion timeout with subsequent session reuse; [`bounded_execution.rs`](../../../langs/core/tests/bounded_execution.rs) adds 9 depth contracts. Open: process-group kill, memory budget, complete compile/image budgets and observer event wiring. |
| Standard stdio MCP execution service over the harness | Experimental / ZIO-009 scope remains bounded | [`langs/mcp/src/main.rs`](../../../langs/mcp/src/main.rs) now implements `initialize`, `notifications/initialized`, `tools/list`, `tools/call`; its six tools are `create_session`, `compile`, `eval`, `run`, `cancel`, `close_session`. Tool results carry the harness JSON envelope in MCP text content; integers use decimal strings and execution failures stay typed. `Budgets.depth` is parsed per run. Each session owns a thread (`Value` is `!Send`), allowing in-flight cancellation by session/run ID; EOF releases process-local sessions. [`mcp_contract.rs`](../../../langs/mcp/tests/mcp_contract.rs) covers lifecycle/tool wrapping, run IDs, capability refusal and cancellation. This source evidence supersedes the old nonstandard-method description, not the historical v0.2.2 release scope. Current binary is `zio-mcp`; unified `zio mcp`, remote restart, complete isolation and long-session acceptance are not claimed. |
| Independent native/browser/WASI application export | A00–A02 verified (accepted 2026-10-12–13; A01 real-browser DOM acceptance completed 2026-11-16) | A00: `zio build INPUT --target native -o APP` produces one executable (runtime + JSON payload + checksummed footer) from source, `.zioc` or `.zioge`; [`bundle_contract.rs`](../../../langs/cli/tests/bundle_contract.rs) runs it with no checkout and no zio on PATH (49 + dynamic eval 50, image entry keeps restored state), refuses damaged payloads and undeclared modules. A01: the same payload contract runs in the browser — `--target browser` emits one HTML (glue URL + inline payload) and `ZioSession.run_bundle` executes it in the wasm engine ([`tools/a01-browser-harness.mjs`](../../../tools/a01-browser-harness.mjs) proves 49/50 through the shipped engine; 2026-11-16 real-Chromium acceptance drove the five site surfaces — REPL mount + interactive run (49/42), function-page DocExecution (completed + `=> "1-:x"`), agent scenario eval_capture output, language-map canvas node click (`#node=l7-query` deep link + detail panel), blocks workshop compose + run — against the renamed `zio_core.wasm` bundle). A02: [`langs/wasi`](../../../langs/wasi) builds a WASI-imports-only runtime (payload compiled in per app); `wasmtime run` produces 49/50, the image entry prints 1, file access needs preopen **and** `--grant`, and browser-only `js/*` dependencies are refused at build time. AOT compilation remains a separate target. |
| Groiz application | Maintained in its own repository | Groiz code, docs and its landing page live in [use-zio/groiz](https://github.com/use-zio/groiz); this repository neither carries nor builds them. The Zio site links to that repository instead of carrying Groiz content. |
| External JS/Rust engine libraries and `inline` | Native QuickJS profile delivered (J00, accepted 2026-10-13, rquickjs 0.11); browser profile separate; Node/TypeScript and generic adapter Planned | J00: [`contribs/native/js`](../../../contribs/native/js) binds a QuickJS realm (rquickjs 0.11, MIT) with identity-checked handles, exact BigInt crossing, non-finite refusal, interrupt and heap-cap limits, and no host authority; [`libs/interop/js.zio`](../../../libs/interop/js.zio) is the Zio wrapper and [`examples/interop/js.zio`](../../../examples/interop/js.zio) the acceptance program (16 engine + Zio contracts). JS is not defined by QuickJS: the [engine adapter contract](specs/2026-10-19-zio-foreign-engine-adapter.md) treats QuickJS, browser and Node as profiles of one JS adapter, with TypeScript transpiled by a pinned compiler. Compiled-execution parity, browser DOM/Worker isolation, Node/npm and the Rust engine (R00) remain separate targets. |
| Generic foreign-engine adapter protocol | Planned / design adopted 2026-10-19 | [Engine adapter contract](specs/2026-10-19-zio-foreign-engine-adapter.md): one Zio engine library plus a versioned host protocol; language differences live in adapters; in-process and sidecar transports share one value/handle/error/capability matrix; foreign source enters through a tagged `#tag[=[...]=]` reader macro rather than an ordinary Zio string; variables/context are shared only by explicit bindings, engine handles, callbacks or a broker, never by exposing the Zio lexical environment; bootstrap Rust and self-hosted Zio use the same path. No implementation yet; ZIO-021/027/028/029. |
| Complete one-install Zio development distribution | Partially implemented; complete acceptance pending | D00/D01: existing installer includes interpreter/compiler, LSP, syntax resources, libraries, docs and native JS; browser WASM ships separately. One-install resource closure, optional offline Rust engine pack and clean-environment acceptance remain targets. See [release scope](../release.md). |
| Rust/JS direct embedding | Existing API foundations / unified contract Planned (ZIO-030) | `language_context` / `eval_source` and WASM `ZioSession` provide existing entry points. Planned public contract covers persistent/isolated contexts, parse/compile/load/eval/call, host bindings, typed values/errors/spans, owner/handle release, budgets/cancellation and capability profiles; direct embedding does not route through CLI/MCP. |
| JS/Python importable host modules and true transpilation | Planned (ZIO-031) | First export wraps compatible Zio runtime/compiled artifacts. It is inbound hosting, not outbound FFI and not runtime-free JS/Python transpilation. True source backends separately declare semantics, eval/macros/condition, source maps and unsupported cases. No new per-backend public registry packages. |
| Desktop/edge target expansion | Linux x86_64/aarch64 released; macOS compiles and installs (2026-10-31, source + local run evidence, not yet release-published); Windows/ARM32 Planned (ZIO-032) | Support binds OS + CPU + ABI/toolchain + profile + board. macOS: the language, toolchain, LSP and JS realm build and pass the workspace suite on aarch64 (2026-10-31, rustc 1.99, `cargo test --workspace` green), `tools/install.sh` assembles a verified standalone tree, and namespace-isolated process execution refuses with `capability-denied` rather than pretending — that boundary stays Linux-only until reimplemented. Release publication for macOS archives awaits CI evidence; Windows/macOS-Intel and ARM32 remain separate. ARM Linux gateways are not bare-metal MCU; see the [target matrix](specs/2026-10-20-zio-distribution-targets-embedding.md#5-目标矩阵与发布门槛). |
| ESP32/MCU firmware | Planned / feasibility unproven (ZIO-033) | ESP32 Xtensa/RISC-V is not ARM. Neither std nor no_std viability is established. Start with host-cross-built runtime + precompiled logic on a named board; separately measure dynamic eval, Flash/RAM/heap/stack/time/handle budgets, watchdog safe-state and update recovery. No hard-real-time or MCU self-build claim; not a current alpha gate. |
| Local condition/handler/restart/cleanup | Experimental / synchronous AST + meta + explicit VM; partial ZIO-006 | [`condition_restart_contract.rs`](../../../langs/core/tests/condition_restart_contract.rs), [`meta_condition_contract.rs`](../../../langs/core/tests/meta_condition_contract.rs) and [`vm_condition_contract.rs`](../../../langs/core/tests/vm_condition_contract.rs) cover dynamic selection before cleanup, scoped/callable restarts, recovery, cleanup error precedence, target spans and protected recur. VM contracts serialize artifacts into fresh contexts, exercise native callbacks and reject malformed recovery instructions. The compiled-compiler corpus and source-less `.zioc` native application also exercise recovery; source-input bundles alone are not VM evidence. Legacy `try/catch` does not intercept restart control transfers. Budget/cancellation conditions, activity suspension and remote restart remain incomplete; no published-WASM acceptance is claimed. |
| Documentation execution and feature exploration | Site delivery ZIO-034; not new backend support | [Roadmap source](../../../apps/site/src/pages/roadmap/index.astro) separates existing/partial/planned features. Doc examples use a real WASM module Worker with editable source and output/errors; stop/timeout destroys the Worker and session. No direct page DOM/native filesystem/process/device/model host. This is **not a secure sandbox**: existing JS interop can reach Worker APIs including network; trusted code only. Full Playground is separately DOM-capable. Planned/unsupported features never auto-evaluate; current delivery acceptance belongs to ZIO-034. |
| Source formatter (`zio fmt`) | Experimental | [`langs/core/src/fmt.rs`](../../../langs/core/src/fmt.rs) is a layout pass over the token stream — atoms are reproduced exactly as read, `;` comments are attached to the forms they follow, and the output is idempotent (contracts in `fmt.rs` and [`langs/cli/tests/fmt_contract.rs`](../../../langs/cli/tests/fmt_contract.rs), including a whole-repository idempotence walk). `zio fmt` formats stdin or files with `--write`/`--check`; the LSP answers `textDocument/formatting` with the same formatter. |
| `zio lsp` language-server delegation | Experimental | `zio lsp` execs the `zio-lsp` installed beside the `zio` binary and passes the arguments through; editors may still start `zio-lsp` directly — both paths run the same server. |
| LSP and Tree-sitter implementation resources | Experimental | [`contribs/language-server/src/main.rs`](../../../contribs/language-server/src/main.rs), [`contribs/tree-sitter-zio/grammar.js`](../../../contribs/tree-sitter-zio/grammar.js); current source exists, complete installation/inline injection/protocol coverage remains separately verified. |
| Process capability and pacman updater | Planned | [approved applications design](specs/2026-08-10-zio-vm-applications-site-design.md) |
| Numeric kernel and scientific API | Planned | [approved applications design](specs/2026-08-10-zio-vm-applications-site-design.md) |
| Pipeline DSL (`pipeline` macro) | Experimental (MVP) | [`libs/std/pipeline.zio`](../../../libs/std/pipeline.zio) — filter/map/aggregate-count/emit stages; expansion errors for unknown stages; compile-time ExpandError semantics remain Planned |
| Homoiconic learner (`learn-function`) | Experimental | [`libs/learning/learn.zio`](https://github.com/use-zio/groiz) — generation loop over the proposer protocol ([ADR-016](../../design/adrs.org)): untrusted proposers emit candidate strings; reader + closed-world whitelist gates, canonical dedup, eval budget (`:max-generations`/`:max-evals`) and per-candidate error isolation live in the loop; enumerator demoted to `make-enum-proposer`, `make-llm-proposer`/`make-hybrid-proposer` in [`libs/loom/proposer.zio`](https://github.com/use-zio/loom/blob/main/libs/loom/proposer.zio); contracts in [`langs/cli/tests/libs/learn.zio`](https://github.com/use-zio/groiz) + [`contribs/native/loom/tests/learn3_contract.rs`](https://github.com/use-zio/loom/tree/main/contribs/native/loom/tests). Seeded search, compile cache, fuel-budgeted sub-VM remain Planned |
| Feedback policy and teacher protocol | Experimental | Feedback policy is pure Zio ([`libs/learning/learn/feedback.zio`](https://github.com/use-zio/groiz/blob/main/feedback.zio)): field-scoped precedence, human-over-teacher, conflict isolation, abstain as a first-class value, frozen dataset revisions. Teacher protocol in [`contribs/native/loom/src/teacher.rs`](https://github.com/use-zio/loom/blob/main/contribs/native/loom/src/teacher.rs) with capability declaration, soft-output vocabulary alignment, license checks and proposal-typed programs; HTTP adapter + 16 contracts in [`contribs/native/loom/tests/teacher_contract.rs`](https://github.com/use-zio/loom/blob/main/contribs/native/loom/tests/teacher_contract.rs). The store, artifact and role-gated persistence layer this policy was originally exercised against lived in the separate Groiz project |
| Self-learning acceptance task (geometry image + sensor XOR) | Experimental | [`examples/self-learning/generate.py`](../../../examples/self-learning/generate.py) — grouped splits (0 leakage), missing-modality abstain contract, holdout container stores no label byte; `python examples/self-learning/generate.py --self-check`; frozen gates in [`examples/self-learning/task.json`](../../../examples/self-learning/task.json) and [`examples/self-learning/protocol.json`](../../../examples/self-learning/protocol.json) |
| Joint code/weight learning data (Zio) | Experimental | the model description is Zio data and structural candidates are rewrites of it ([`libs/learning/learn/model.zio`](https://github.com/use-zio/groiz)); recipes declare consumable signals, budgets and init policy ([`libs/learning/learn/recipes.zio`](https://github.com/use-zio/groiz)); allocation policy for parallel populations is pure Zio ([`libs/learning/learn/population.zio`](https://github.com/use-zio/groiz)). The training driver that consumed them, with its measured lift numbers, lived in the separate Groiz project |
| Experience indexes, abstraction and reuse (Zio) | Experimental | structural, behavioural and semantic indexes over the existing signal/observation/prediction records — no second fact store; behavioural fingerprints carry a named probe set and are never compared across sets; semantic vectors carry an encoder id and a **space version**, and a query at a different version is refused without an explicit migration. Four refusals are enforced and tested: a semantic near-neighbour never merges into a different AST, probe sets never mix, retrieval never crosses a licence, and a capability derived from a retracted source refuses to load. Abstraction promotion is gated on original-task regression AND a new-task evaluation ([`libs/learning/memory.zio`](https://github.com/use-zio/groiz), [`libs/numa/vector.zio`](../../../libs/numa/vector.zio)); 28 + 23 library markers in [`langs/cli/tests/libs/memory.zio`](https://github.com/use-zio/groiz) and [`vector.zio`](../../../langs/cli/tests/libs/vector.zio). The record store and the negative description-length measurement lived in the separate Groiz project |
| ZOS retained as core; toolchain self-hosting direction | Adopted / Further implementation planned | Existing compiler/VM/staged checks are listed above. [Current design](specs/2026-10-11-zio-language-toolchain-design.md) and L00–L02 require the Zio reader/evaluator/front end and full first-stage semantic coverage; editor or code-as-data examples do not replace that acceptance. |
| Numa official standalone computation library | Planned | [Architecture boundaries](../../design/zio-architecture.org), plan C00–C02. Independently versioned/installed arrays, numeric/vector/matrix and backend interfaces, consumed by applications and a numerical program. Existing vector/CPU components are starting points; current float ordering/cosine scale need correction. No GPU/native-speed claim. |
| Rill CLI library component | Experimental source / Standalone release planned | [`libs/rill/cli.zio`](../../../libs/rill/cli.zio) implements data-driven options/subcommands/help parsing. This documentation update did not run its contract; independent versioned release remains a distinct target, not evidence the library directory is absent. |
| Concurrency model decision | Adopted (ADR-014) | threads bind to the VM phase; AST interpreter stays single-threaded; `Value` !Send is verified |
| Memory model (Arc cycles) | Known, anchored (ADR-015) | self-referential closures leak by design until the VM-phase GC decision |
| Landing site | Stable | Astro static build: [`apps/site/src/pages/index.astro`](../../../apps/site/src/pages/index.astro) (landing), [`apps/site/src/pages/agent/index.astro`](../../../apps/site/src/pages/agent/index.astro) (Agent & LLM), wasm engine committed at `apps/site/public/wasm`, rebuilt with `tools/build-wasm.sh` |
| Groiz landing page | Maintained in use-zio/groiz | The Groiz exposition page left this repository with the product rename; the site links to [use-zio/groiz](https://github.com/use-zio/groiz) instead of carrying Groiz content |

The unified future CLI covers `compile/build/image/self-build/fmt/lsp/mcp`.
The first six entry groups already exist; the final one remains the standalone
`zio-mcp` above. Self-bootstrap retains Rust mechanisms and does not imply MCU
self-build. `.zioc`, static images and native/browser/WASI outputs already have
separate contracts; embedded libraries, firmware and JS/Python modules are
additional planned artifacts, not evidence of machine-code AOT.

The stable reader row now includes the set literal: `#{…}` reads as a
map-backed `set` from the bootstrap stdlib, and quasiquote (`` ` ``/`~`/`~@`)
is an Experimental evaluator feature — both are contract-covered (see the
rows above).

## Work-package acceptance and recheck baseline (L00–L02 / M00–M02 / A00–A02 / J00–J01 / R00 / E00 / D00–D01)

Dates and versions are the work-package acceptance records from the
[toolchain plan](plans/2026-10-11-zio-language-toolchain.md);
the recheck commands reproduce the recorded observation. This table retains
the historical record; the separate current-run section identifies which
commands were exercised on 2026-10-16.

| Package | Status | Accepted (date / version) | Primary evidence | Recheck entrypoints |
| --- | --- | --- | --- | --- |
| L00 semantics & execution baseline | Historically accepted | 2026-10-11 | [`langs/core/tests/toolchain_contract.rs`](../../../langs/core/tests/toolchain_contract.rs) (28 contracts), [`examples/toolchain/semantics.zio`](../../../examples/toolchain/semantics.zio) (16-line output); 238 tests | `cargo test -p zio-core --test toolchain_contract`; `cargo run -p zio-cli -- examples/toolchain/semantics.zio` |
| L01 metacircular reader/eval/expand | Historically accepted | 2026-10-11 | [`langs/core/assets/interpreter/`](../../../langs/core/assets/interpreter) `reader.zio`/`evaluator.zio`/`expand.zio`; [`meta_interpreter_contract.rs`](../../../langs/core/tests/meta_interpreter_contract.rs) (17); 258 tests | `cargo test -p zio-core --test meta_interpreter_contract`; `cargo run -p zio-cli -- examples/toolchain/meta-eval.zio` |
| L02 staged self-hosting | Historically accepted | 2026-10-11 | [`self_hosting.rs`](../../../langs/core/tests/self_hosting.rs) (4); `self-build --verify`: Stage 1/2/3 canonical byte-equal (739,890 B each), sum=10, closure=15 | `cargo run -p zio-cli -- self-build --verify`; `bash tools/smoke-self-build.sh` |
| M00 image graph format | Historically accepted | 2026-10-11 | [`langs/core/src/image/mod.rs`](../../../langs/core/src/image/mod.rs), `wire.rs`; [`image_contract.rs`](../../../langs/core/tests/image_contract.rs) (13) | `cargo test -p zio-core --test image_contract` |
| M01 save/restore | Historically accepted | 2026-10-12 | `image/` `save.rs`/`restore.rs`; `image_contract.rs` (22); [`examples/toolchain/image-session.zio`](../../../examples/toolchain/image-session.zio) | `cargo test -p zio-core --test image_contract` |
| M02 image CLI + restore grants | Historically accepted | 2026-10-12 | [`langs/cli/src/commands.rs`](../../../langs/cli/src/commands.rs) (`image save/inspect/run`, `compile -o`); `image_contract.rs` (23); [`tools/smoke-toolchain-artifacts.sh`](../../../tools/smoke-toolchain-artifacts.sh) (save 538,764 B, 350 nodes; canary refusal; grant file read) | `bash tools/smoke-toolchain-artifacts.sh`; `zio image save/inspect/run` against `examples/toolchain/image-session.zio` |
| A00 native bundle | Historically accepted | 2026-10-12 | [`langs/cli/src/bundle.rs`](../../../langs/cli/src/bundle.rs); [`bundle_contract.rs`](../../../langs/cli/tests/bundle_contract.rs) (4): 49 + dynamic eval 50, checksum refusal, undeclared-module build refusal | `zio build examples/toolchain/app.zio --target native -o /tmp/zio-app && /tmp/zio-app`; `cargo test -p zio-cli --test bundle_contract` |
| A01 browser bundle | Accepted — real-browser DOM acceptance completed 2026-11-16 | 2026-10-12 | [`langs/core/src/bundle.rs`](../../../langs/core/src/bundle.rs) + `ZioSession.run_bundle`; [`tools/a01-browser-harness.mjs`](../../../tools/a01-browser-harness.mjs) (49/50 through the shipped engine, Node WASM channel — not browser rendering) | Build HTML with `cargo run -p zio-cli -- build examples/toolchain/app.zio --target browser -o /tmp/zio-app.html`, then `node tools/a01-browser-harness.mjs "$PWD/apps/site/public/wasm/zio_core.js" "$PWD/apps/site/public/wasm/zio_core.wasm" /tmp/zio-app.html`; 2026-11-16 real-Chromium acceptance: the five site surfaces (REPL mount/interactive 49+42, DocExecution `=> "1-:x"`, agent eval_capture output panel, /map/ canvas click → `#node=l7-query` + detail panel, /blocks/ block insert → preset → run output) all passed against the renamed bundle |
| A02 WASI bundle | Historically accepted (wasmtime-cli 24.0.0) | 2026-10-13 | [`langs/wasi`](../../../langs/wasi) (`zio-wasi`, WASI-imports-only); [`tools/build-wasi.sh`](../../../tools/build-wasi.sh) (43 KB runtime template); `bundle_contract.rs` (9: native 4, engine 1, WASI 3, refusal 1) | `zio build examples/toolchain/app.zio --target wasm-wasi -o /tmp/zio-app.wasm && wasmtime run /tmp/zio-app.wasm`; `bash tools/build-wasi.sh` |
| J00 native QuickJS engine | Historically accepted (rquickjs 0.11 / QuickJS, MIT) | 2026-10-13 | [`contribs/native/js`](../../../contribs/native/js) (`zio-js`; identity-checked handles, BigInt, limits, no host authority); [`js_contract.rs`](../../../contribs/native/js/tests/js_contract.rs) (11) + [`interop_contract.rs`](../../../contribs/native/js/tests/interop_contract.rs) (5); [`examples/interop/js.zio`](../../../examples/interop/js.zio) | `cargo run -p zio-cli -- examples/interop/js.zio`; `cargo test -p zio-js` |
| J01 JS cross-execution parity | Not implemented | — | plan J01 checklists unstarted (compiled-parity, browser DOM/Worker isolation) | none yet; continuation → ZIO-015 |
| R00 Rust engine + stable ABI | Not implemented | — | plan R00 checklists unstarted (versioned C ABI, offline engine pack) | none yet; continuation → ZIO-021 |
| E00 inline / tagged source blocks / tooling | Not implemented | — | plan E00 checklists unstarted (inline macro, `#tag[=[...]=]` reader macro, injections, LSP) | none yet; continuation → ZIO-021 |
| D00 complete default distribution | Partially implemented; complete acceptance pending | — | `tools/install.sh` and release workflow assemble native development resources; browser assets remain separate, optional Rust pack absent | `ZIO_PROFILE=debug bash tools/install.sh /tmp/zio-install`; clean-install/full-resource checks → ZIO-016 |
| D01 all-target release acceptance | Acceptance outstanding | — | Existing release CI is not a completed all-target/offline acceptance table | `bash tools/smoke-toolchain-artifacts.sh` covers native only; full matrix → ZIO-017 |

## Paca task alignment (ZIO-001..034)

Task status and scheduling live only in paca (zio project `84831034-2dfc-4d7b-8983-a2e2027d6530`); [`zio-task-list.md`](zio-task-list.md) mirrors requirements and prerequisites, not live completion status. Capability rows above describe implementation and evidence; they do not assign paca completion states. Adopted contracts cover [query metadata](../../book/language-reference.org), [condition/restart](specs/2026-10-16-zio-condition-restart-contract.md) and [execution harness](specs/2026-10-16-zio-execution-harness-contract.md); a contract does not complete its implementation.

Old-package continuation per [task-list §6](zio-task-list.md): J01→ZIO-015, D00→ZIO-016, A01/A02/D01→ZIO-017, R00/E00→ZIO-021. L00–L02, M00–M02, A00, A02 and J00 are historically accepted above and are not restarted; their remaining gaps (A02 pinned wasmtime run, per-app WASI compilation without local rustc) live in the continuation tasks; A01's real-browser acceptance closed 2026-11-16.

The former heading anchor is retained for existing links:
<a id="paca-task-alignment-zio-001025"></a>

ZIO-030 (P1/M4) covers direct embedding; ZIO-031 (P2/M4) host modules and
transpilation boundaries; ZIO-032 (P1/M4) desktop/edge targets; ZIO-033 (P2/IoT)
MCU firmware; ZIO-034 (P1/docs/site) this documentation/site delivery.
ZIO-016/017 acceptance now includes the accepted same-version/fewer-package
direction without marking those release tasks complete. These logical numbers
are the task-title labels; paca's generated `#number` includes Epic records.

## Current-run evidence — 2026-10-16

Linux x64, workspace 0.2.1, revision and dirty-tree qualification as above.
These are CLI observations, separate from the historical contract counts.

| Executed command | Observed result | Limit |
| --- | --- | --- |
| `cargo run -p zio-cli -- examples/toolchain/semantics.zio` | 16 expected output lines, including `15`, `10`, `(+ 3 1)`, `true`, `500500`, `120`, and exact i64 maximum | Source-loading path; not proof of independent VM execution |
| `cargo run -p zio-cli -- examples/toolchain/meta-eval.zio` | Same 16 lines via explicit metacircular example | Not a full three-executor regression suite |
| `bash tools/smoke-self-build.sh` | Stage 1/2/3 each 739890 bytes; exact canonical byte equality; fresh compiled entries; `sum=10 closure=15` | Rust bootstrap and VM remain |
| `cargo run -p zio-cli -- examples/interop/js.zio` | Exact BigInt `9007199254740993`, callback `42`, `no process: true` | Native QuickJS only; J01 parity not checked |
| `bash tools/smoke-toolchain-artifacts.sh` | Save/inspect/run, grants/canary refusal, compilation, standalone native apps and damaged-payload refusal passed | No browser/WASI or clean developer-install check |

Outstanding: pinned WASI run, fresh-install resource closure and
long-session reclamation. Real-browser DOM acceptance closed 2026-11-16
(five site surfaces in real Chromium, renamed `zio_core.wasm` bundle).
No current-run claim is made for the remaining targets.

### Query implementation verification (ZIO-004)

The same HEAD plus the uncommitted query implementation was exercised after the
baseline above; this is not a newly tagged release or a complete M1 claim.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test --workspace --no-fail-fast` | 391 passed, 0 failed, 0 ignored across 38 test suites (including zero-test/doc-test targets); query contract 11 passed | Default feature set; not every optional transport feature |
| `cargo run -p zio-cli -- examples/toolchain/query.zio` and interactive REPL | Help, structured native/source descriptions, examples, search and not-loaded module results; `PASS query metadata`, explicit call 42 | Querying did not execute the target; subsequent explicit call did |
| Native build of `query.zio`, run from `/tmp` with an empty environment and no checkout on PATH | `PASS query metadata` and 42 | Native application smoke, not complete developer-install acceptance |
| `bash tools/build-wasm.sh`; Node smoke of the resulting engine | Query example, plain comments, class kind and capability flags passed | Browser engine rebuilt from current core |
| Chromium playground submit | Structured result `[:native false]`; screenshot captured | ~~Existing browser IoHost writes help to console, not the page result pane~~ Resolved in 0.5-dev: `ZioSession.eval_capture` returns `{value, output, error}` and the site renders captured output in the result pane |
| `cargo fmt --all --check` | Passed | Rust formatting only |
| `cargo clippy -p zio-core --lib --message-format=json` | No diagnostics in the two new query modules; 114 other warnings remain | **Strict workspace Clippy is not green**; existing Arc/non-Send/Sync and other warnings were not suppressed or broadly refactored |
| CI-parity Clippy (`.github/workflows/ci.yml` flags, `RUST_MIN_STACK=134217728`) | Passed across the workspace and all targets | Uses the repository's existing explicit lint allow-list; does not claim the bare strict invocation is clean |
| `bun run build` in `apps/site` | 93 static pages generated | Existing Shiki/MDX warnings remain; not a deployment |

The query contract and implementation passed specification then code-quality
review by an OMP `baocloud/DeepSeek-V4-flash` child. Runtime harness, MCP,
condition/restart, long-session GC and remote resume remain separate tasks.

## Documentation exploration acceptance — 2026-10-20

ZIO-034 was exercised on local production-built pages from HEAD `f8a2526` plus
the uncommitted documentation/site changes. This is not a deployment, release,
new compiler backend or platform-support claim. The existing WASM files were
reused; no Rust runtime source changed.

| Surface / scenario | Observed result | Boundary |
| --- | --- | --- |
| `bun run build` in `apps/site` | 98 static pages built; MDX bundler directive warnings remain | No Rust tests or new-platform acceptance |
| `/roadmap/`, real Chromium | Five dependency-ordered stages; 13 searchable capabilities; status/environment filtering, empty/reset state and feature deep links worked | Planned targets have no pretend runnable example |
| Four online feature examples | Expressions `(7 36 {:answer 42})`, macro `42`, query `(:native false)`, object slot `10` | Browser core, not native/FFI/backend parity |
| Worker evaluation | Captured `doc output` and exact integer `1234567890123456789`; later evaluation read a prior definition and returned `42`; parse error then valid evaluation recovered | Definition persistence belongs to this Worker, not the native fresh-context harness |
| Infinite evaluation | Page search remained responsive; Stop returned `Cancelled`; a 1-second ceiling returned `TimedOut`; both discarded state and allowed a new run returning `42` | Worker termination, not VM heap isolation or rollback |
| Output handling | 3,000 printed lines were truncated at the capture limit; final result `3000` remained visible; HTML-looking output stayed text | Output/result limits do not bound total runtime heap |
| MDX, Markdown and API reference | `/syntax/` example returned `3`; the `zio` fence in `/docs/language-reference/` returned `42`; API signatures kept highlighting with no execution action, real examples loaded into the editor | External libraries are not automatically loaded: a Datalog example reported missing `transact`, rather than a fabricated result |
| 1440px desktop and 390px mobile | Visual inspection; mobile search and execution returned `mobile` / `42`; editor and cards fit the viewport | No hardware, Windows/macOS or MCU execution |

To repeat: build and serve `apps/site/dist`, visit `/roadmap/`, load a feature
with “在此探索”, then explicitly run it. Define a variable and read it in a
second run; stop or time out an infinite loop and verify that variable is no
longer bound. `/syntax/`, `/docs/language-reference/` and `/reference/std-datalog/`
exercise the three documentation rendering paths. Only trusted code should run:
JS interop can access Worker APIs including network.
## Interrupted harness output verification — 2026-10-21

ZIO-008 slice on the current Linux x64, workspace 0.2.2 working tree; not a
release or a completion claim for the remaining budget/isolation work.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test harness_contract` | 17 passed; new timeout regression failed before the fix (`[]` instead of `["keep"]`) and passed after it | Native harness only |
| `cargo test -p zio-mcp --test mcp_contract` | 6 passed | Existing lifecycle, capability, cancellation and RunId contracts |
| `cargo build -p zio-mcp`, then real stdio `initialize` / `tools/call` | Both timeout and in-flight cancellation retained `output: ["ok"]`, one `OutputTruncated` event and matching nonzero envelope/error fuel counts; value was null | Fuel explicitly enabled; cancellation sent after the program had time to print |
| Next eval and close on each interrupted session | Returned exact integer `3`, fresh RunId, empty output/events, then closed successfully | Not long-session GC, rollback, process-group isolation or remote restart |

Wire scenario: create a session with fuel `1000000000000`, output cap 4 bytes,
and a 250 ms timeout; evaluate
`(print "ok") (print "overflow") (defn spin () (spin)) (spin)`.
For cancellation, use a 5-second timeout and send `cancel` after 1 second.
Then evaluate `(+ 1 2)` in the same session and close it.

## Image pre-run cancellation verification — 2026-10-22

ZIO-008 native harness slice, Linux x64 workspace 0.2.2 working tree; not a
release or completion claim for image execution budgets or host isolation.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cancel_flag_before_run_image` | Failed before the fix: missing-file I/O error won over pending cancellation; passed after the fix, with zero fuel/output/events and no stale cancellation on the next missing-file run | Cancellation consumed before image I/O |
| `cargo test -p zio-core --test harness_contract` | 18 passed; scalar image restore now requires exact integer `3`, rather than accepting either an error or a value | Self-contained scalar image, not module-bearing image compatibility |
| `cargo test -p zio-core --test condition_restart_contract` | 20 passed, including existing uncommitted restart scope regressions | Native AST coverage, not explicit VM parity |
| `cargo test -p zio-mcp --test mcp_contract` | 6 passed | Existing standard MCP lifecycle and cancellation contracts |
| Real stdio MCP `cancel` → `run` on missing image → `eval (+ 1 2)` → close | `Cancelled` with zero fuel and empty output/events, then exact integer `3` with a fresh RunId; before the fix the cancellation leaked into the next eval | Pending session cancellation, not non-cooperative host-call interruption |

## Source-defined metacircular recovery — 2026-10-22

Native Linux x64 workspace 0.2.2 working tree, not a tagged or published release.
Rust supplies `interpreter/condition` value/error mechanisms; target handler
search, restart selection and cleanup/recur unwind execute in `evaluator.zio`.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| New `meta_condition_contract` | Four initial tests failed on missing forms/cleanup before implementation; all five final tests passed, covering shared AST/meta recovery cases, validation categories, original-first cleanup errors, target spans and per-iteration cleanup | No explicit-VM conformance claim |
| `RUST_MIN_STACK=134217728 cargo test --workspace` | 440 passed across 43 suites | Current working tree includes previously uncommitted harness/restart changes |
| Workspace/all-target Clippy with CI allow-list; owned Rust `rustfmt --check` | Passed | No new lint suppression |
| Rebuilt `zio-mcp`, real stdio lifecycle and `tools/call` | AST/meta both returned fallback `42` with cleanup output, retry `2`, abandon `0`; meta cleanup failure retained `original` before division-by-zero and still printed `remaining`; same session then returned `3` and closed | Native source build only; browser/WASM, remote recovery and budget/cancellation conditions remain unverified or unimplemented |

## Current-run evidence — synchronous explicit VM recovery (2026-10-24)

Source working tree based on `0e66ced`; these observations are not a new release or a browser/WASI acceptance.

| Check | Observed result | Boundary |
| --- | --- | --- |
| New `vm_condition_contract` | Ten tests passed: fresh-context wire execution, live dynamic handlers, repeated recovery, lexical cleanup definitions, legacy catch boundaries, source locations, protected recur, callback isolation, deep VM calls and malformed control data | Original five-test baseline failed on missing VM forms; synchronous native execution only |
| `cargo test --workspace --all-features` | 470 passed across 44 suites | Default-feature inventory is separately generated as 451 tests |
| `cargo fmt --all -- --check`; CI-flag workspace/all-target Clippy | Passed | No new lint suppression |
| `bash tools/smoke-self-build.sh` | Stage 1/2/3 each 870,030 bytes, byte-identical; compiled entries verified; sum=10 and closure=15 | Rust bootstrap/VM retained; not Rust-free or machine-code AOT |
| Real `.zio` → `.zioc` → native application, then delete source and module | Recovery printed `cleanup` then `42`; cleanup-defined mutual bindings returned `42`; protected recur printed `0`, `1`, `2` then returned `2` under an empty environment | Unlike source-input bundles, this runs explicit portable bytecode |
| Real uncaught condition from source-less `.zioc` application | Preserved `oops`, payload `7`, line 2 / column 9, matching AST | Exact signal-name provenance, not just matching error text |
| `bash tools/project-status.sh --check` | Passed | Inventory and matrix evidence links only |

Budget/cancellation conditions, GC/long-session cleanup, activity suspension, remote restart and published-WASM runtime acceptance remain separate work.

## Recursion depth budget verification — 2026-10-26

Source working tree on `cab653d` (dev) with the depth-budget slice uncommitted;
Linux x64, not a tagged release and not a completion claim for memory budgets,
process isolation or mid-run cancellation.

Before: `(defn deep [n] (if (zero? n) 0 (+ 1 (deep (- n 1))))) (deep 1000000)` with
`--step-limit 1000000000 --timeout-ms 60000` aborted the process (`stack overflow,
aborting`, exit 134, signal SIGABRT, debug CLI 2026-10-25 tree) — no envelope, no
structured error. After the slice the same run reports a failed envelope.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| Same repro, framed bounded run (`--entry main --step-limit 1000000000 --emit-framed`) | `status failed`, `error "execution stopped: call depth 100000 reached the depth ceiling of 100000"`, exit 1; before the slice: SIGABRT with no output | Debug CLI; release untested this slice |
| Same run with `--depth-limit 100` | Fails fast at depth 100, same structured shape | — |
| `(deep 50000)` plain script and via `--entry` | Completes, result `50000` — stacker segments carry frames past the 8 MiB thread stack | ~20 s debug CLI at 50 k frames; release not separately timed |
| Tail loop `(loop [i 0] (if (< i 3000000) (recur (+ i 1)) i))` via `--entry`, default budgets | `completed`, result `3000000` — trampolined loops charge no depth | — |
| REPL pipe of `(d 500000)` then `(+ 1 2)` | Depth error printed, REPL survives, next input returns `3` | — |
| `cargo test -p zio-core --test bounded_execution` | 9 passed (structured depth error, default ceiling armed, `Some(0)` lift, 5 000-frame legit depth, tail-loop-no-depth with ceiling 10, reader nesting refusal, cyclic-scope `Debug` bounded, all-budgets interplay, source location) | Native AST evaluator only |
| `cargo test --workspace --all-features` | All suites passed, 0 failed — re-run on the merged main+dev tree (2026-10-26) | Also passed pre-eval_list-rewrite in the original slice |
| Criterion vs same-day pre-change baseline (release) | `loop_1k` −5.4 %, `loop_10k` −4.6 %, `fn_call` −5.9 %, `closure_call` −16.5 % (eval_list no longer clones argument forms per call); `map_over_15` +1.8 % (depth/stack probe per native HOF element call) | Micro-benchmarks on one machine; not an end-to-end claim |
| Buggy entry dispatch found while verifying | `call_entry`/app-entry applied `into_value()` to `apply`'s result: an entry whose body ends in a call returned `TailCall` and panicked; the panic then re-aborted formatting cyclic envs via derived `Debug`. Fixed: trampoline via `bytecode::call_value`; `Env` Debug is now cycle-bounded | Panic path verified via gdb backtrace; other `into_value` callers evaluate non-tail and are unchanged |

Remaining boundaries: wasm32 hosts get the depth ceiling API but no segment
grower and no default ceiling (browser abort surface unchanged); structural
native recursion on extreme runtime data (e.g. equality over loop-built
million-deep lists) is not covered by the evaluator budget; the self-hosting
compiler's own form walk predates this slice and is tracked by its own test.

## Numeric literal boundary acceptance (WP-01) — 2026-11-05

ADR-028 phased decision applied: integer-syntax literals beyond the signed
64-bit range are refused at read time (Rust and Zio readers) with the
literal's span, never silently re-read as an approximate float; tokens
without digits (`inf`, `nan`) stay symbols. Refusal is transitional until
the handle-heap migration (ADR-022) frees the value representation for
arbitrary-precision integers.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test numeric_boundary_contract` | 12 passed: i64 endpoints exact through read→compile→VM; out-of-range literals refused with the literal's line (`9223372036854775808`, `-9223372036854775809`, embedded in a form); `2^53±1` integral and exact; float syntax unchanged; `inf`/`NaN` read as symbols; checked overflow/div-zero/`i64::MIN ÷ -1` errors; mixed ordering at i64 edges; wire serialize→deserialize→execute round-trip keeps i64 digits and float bits; image encode→restore round-trip exact; printing exact; JSON boundary | New contract file; VM path per ADR-021 |
| `cargo test --workspace --all-features` | All 26 suites passed, 416 executed tests, 0 failed (idle machine) | Baseline count 476 is the discovery total, not executions |
| Wire float marker fix found while verifying | `constant_to_value_marker` emitted float constants as `{:kind :float :bits …}` while the compiler and decoder use `:value` — `deserialize_module`→`execute_module` failed for any module holding a float constant. Fixed to `:value`; covered by the wire round-trip test | Pre-existing defect, surfaced by WP-01 |
| `harness_contract::max_duration_retains_output_and_truncation_event` | Passed standalone and in idle full runs; failed twice only when several `cargo test` pipelines ran concurrently — the 100 ms deadline can fire during per-form compile before the first `println` executes, retaining empty output | Pre-existing timing fragility under machine load, unchanged by this slice; not a WP-01 regression |
| JSON profile | i64 integers exact both endpoints, stringify round-trip exact, 2^63..2^64 refused; wider numbers follow the declared JSON interchange boundary (f64), documented in `builtins/json.rs` | FFI value surfaces unchanged (no new types), existing zio-js contracts still pass |


## Compiler environment isolation acceptance (WP-02) — 2026-11-05

The `COMPILER_RESERVED` refusal table is deleted, replaced by real
environment isolation: natives, syntax helpers and stdlib live in a shared
base; the user root (`ctx.env`) and the private compiler env
(`ctx.compiler_env`) are siblings under it. The frontend bundle installs
into the compiler env, so user `:refer` / `def` shadowing of `get`, `map`
and every other frontend-resolved name is allowed — user calls use the
user binding, later units still compile through the untouched frontend.
The compiler reads user macros through the engine root env during macro
expansion (`interpreter/env :lookup 0`).

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test vm_loader_contract` | 12 passed, including four new isolation contracts: `:refer [get]` shadowing accepted with user-binding resolution and correct later compilation; top-level `(def get …)` keeps subsequent units compiling; `zc-*` helpers unresolvable from user code while present in `compiler_env`; user macro expansion still finds user macros under shadowing | REPL/script/require path (run_source per-form semantics) |
| `cargo test -p zio-core --test toolchain_contract` / `--test self_hosting` | 29 / 4 passed — VM semantics and self-hosting unchanged | — |
| `cargo run -p zio-cli -- self-build --verify` | Stage 1/2/3 canonical wire bytes equal; installed frontend verified compiled in `compiler_env`; known answer `sum=10 closure=15` | Fixed point holds under the new env layout |
| `cargo test --workspace --all-features` | All 26 suites passed, 416 executed tests, 0 failed | Idle machine |
| Loader inheritance fix found while verifying | Per-module child contexts previously re-derived an empty compiler env; `LoadProfile` now carries the installing context's `compiler_env` (`with_shared_modules_and_compiler`), and `register`'s idempotence guard consults the base env — otherwise a `require` inside a meta evaluation silently fell back to the VM path (caught by `native_callbacks_and_module_initializers_keep_the_meta_engine`) | Meta module loads stay on the meta engine |


## Per-form compile cost measurement and span-decode fix (WP-04) — 2026-11-05

The planned "pre-compiled frontend artifact + lazy upgrade" direction was
**refuted by its own measurement** and reverted; the measured finding is the
deliverable, together with the one change that did pay.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| Phase split of one small form (release, arm64, compiled frontend installed) | `zi-read` ≈ 0.45 ms, `zio--compile` ≈ 1.5 ms, `execute_module` ≈ 7 µs — per-form cost lives in the compiler's own VM execution and the reader; the interpreted-vs-compiled frontend differs by only ~0.2 ms per form | Temporary probe, numbers recorded here and in the baseline |
| 40-form unit, interpreted path vs lazy-upgrade path | 94 ms vs 145 ms (3 samples each): the ~68 ms install never pays back at realistic form counts — the upgrade was reverted | Debug numbers were 25.7 s self-compile / 10.9 s install; release 4.6 s / 68 ms |
| Span decode via the Rust reader instead of a second Zio-reader pass | Bundle artifact install 1.64 s → 31 ms (53×); every per-form `execute_module` bind stops re-reading the source through the Zio reader | `self_hosting.rs` pins Rust-reader spans equal to VM-path spans; `self-build --verify` still passes with byte-equal stages |
| `cargo test --workspace --all-features` | All suites passed, 0 failed | Idle machine |

Remaining boundaries: the compile/execute spend accounting is still not
separated (fuel stays armed across the compile window); the reader's
per-character record model and the compiler's per-form fixed cost are the
next measured levers, each needing its own slice.



## Heap lifecycle acceptance (WP-05, first collector) — 2026-11-06

ADR-031's first heap is in place: every cycle-capable structure (environments,
binding cells, ZOS objects, generic functions, classes, conditions, futures,
channels) moved from `Arc`/`Rc` onto `Gc` cells in a per-thread instance
registry with a non-moving mark-sweep cycle collector. Strong references keep
the old semantics (O(1) clone, last-drop frees immediately, values escape the
context that made them); the collector adds what refcounting could not do —
unreachable cycles are reclaimed and the reclamation is observable.
Value/language-visible behavior is unchanged: the anonymous ZOS instance
deep-copy clone contract, image/wire round trips, harness value exits and the
self-hosting fixed point all hold without edits to their contracts.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --lib gc::` | 9 passed: immediate refcount free; self-cycle and two-node cycles swept; shared cells and outside-referenced cells kept across collections; cycle reachable from a rooted cell kept, released when the root goes; threshold-triggered automatic collection; stats counters | Substrate unit tests, `-- --test-threads` independent |
| `cargo test -p zio-core --test heap_lifecycle_contract` | 9 passed: recursive-closure cycle collected after the run's context drops; rooted cycle survives repeated forced collections and goes when the root goes; shared handles keep their cell while any root holds it; fuel-starved/failed/restore-failed runs leave live cells at the pre-run level (≤ +8 tolerance); 12-iteration long session reaches a stable live-cell plateau; restored image roots survive a mid-run `(gc-collect)` and remain callable; `(gc-collect)` returns keyword-keyed stats | New contract file per WP-05; per-eval contexts are isolated, so roots are asserted within a run |
| `cargo test --workspace --all-features` | All suites passed, 434 executed tests, 0 failed | Baseline was 416/0 before this slice; the delta is the gc unit tests and the new lifecycle contract |
| `cargo run -p zio-cli -- self-build --verify` | Stage 1/2/3 canonical wire bytes equal | Fixed point holds on the new heap |
| Cycle-capable storage audit | Environments, binding cells, ZOS objects (instance/GF/class), futures, channels are heap cells; Buffer stays `Arc` (bytes only); `NativeFn` closures, registries and context fields are documented outside roots | Compiler install hooks no longer capture the root env — they resolve `engine.env()` at call time; a native-capture root would have made the context graph permanently uncollectable (found by the lifecycle contract, fixed in this slice) |
| Channel shape | `send!` on a full bounded channel and `recv!` on an empty channel now error/return nil instead of blocking forever (single-threaded runtime; the opaque `mpsc` queue also hid queued values from the collector) | Behavior change from a hang to a structured outcome, recorded here and in the ADR |

Boundaries not claimed: no generational or incremental collection, no moving
collector, no per-context heap selection (one registry per thread, matching
the single-thread `Value` discipline), no finalizer semantics, and reclamation
is conservative — cells held only by untraceable native closures or another
heap stay until their holders drop. RSS and pause-time dashboards for
long sessions are host-side observables and are not claimed here.


## First-class continuation acceptance (WP-06, slice 1: local call-cc) — 2026-11-06

ADR-023's complete, multi-shot first-class continuation is live on the
authoritative VM. `(call-cc f)` captures the current continuation as a heap
value and applies `f` to it; `(k v)` is a control transfer that unwinds past
handlers and legacy catch tables (running the abandoned extents' cleanups),
and the chain-owning loop reinstates the snapshot. The capture is the rest of
the capturing *top-level form* (the per-form loading contract's program
structure): a cross-form invoke runs that rest at the invoke site, its value
is the invoking form's value, and later forms continue normally. Multi-shot
holds — the snapshot is cloned per resume, environments are shared handles
(`set!` persists), and pre-capture effects neither rewind nor re-run. Re-entry
is ordinary execution: fuel keeps charging, and exhaustion stops the resumed
path like any other.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test --workspace --all-features` | All suites passed, 444 executed tests, 0 failed | Prior baseline 434/0; the delta is the continuation contract |
| `cargo test -p zio-core --test continuation_contract` | 10 passed: escape-and-resume through stored continuations; multi-shot delivery with pre-capture effects not re-run; first-class storage/return; deterministic cleanup trail (abandoned extent's cleanup at escape, again at the resumed extent's exit); rooted continuation survives a forced `(gc-collect)` and still invokes; re-entry charges fuel and a runaway resumed path exhausts the ceiling; cross-run invocation rejected with bindings isolated; continuation arity enforced; AST/meta surface rejects call-cc with a typed error | New contract file per WP-06; dynamic-wind and MCP remote resume are later slices |
| `cargo run -p zio-cli -- self-build --verify` | Stage 1/2/3 canonical wire bytes equal after the compiler gained the `call-cc` lowering | Fixed point holds; the compiler lowering is now part of the bundle |
| VM semantics unchanged | `vm_condition_contract`, `harness_contract`, `heap_lifecycle_contract`, `self_hosting` all pass unchanged | Handlers/restarts/cleanups behave exactly as before the capture path existed |
| Unbounded-fuel accounting fix found while testing | `Observation::spend_fuel_by` returned early at `ceiling == 0` without accumulating — unbounded runs reported zero fuel. Fixed to accumulate always; ceiling logic unchanged | Pre-existing observability gap, surfaced by the continuation fuel contract |
| Owner binding | The run token is minted per dynamic chain (per run); a later session's invoke is a typed rejection ("continuation invoked outside its owning run") | Per-form loops of one engine share the chain, so interactive lines and per-form execution stay invocable |

Boundaries not claimed in this slice: `dynamic-wind` before/after thunks (the
form is reserved with a typed AST rejection; its VM implementation and contract
are the next slice), MCP remote pause/resume (needs the run-id/version/expiry
protocol design per WP-06), capture across a native Rust frame (invoke across
abandoned native frames discards their partial work — documented rule), and
serializing continuations (refused by the image format).

## Dynamic extent acceptance (WP-06, slice 2: dynamic-wind) — 2026-11-07

`(dynamic-wind before thunk after)` is live on the authoritative VM with
activation-identity extents: the VM opens a `DynFrame::Wind` (unique id plus
the two hook values as traced heap cells) after running `before`, and closes
it at `EndDynamicWind` around an inline, deliberately non-tail thunk call.
Every escape — error, restart transfer, continuation invocation — runs the
abandoned extents' `after` hooks innermost-first; continuation re-entry
reinstalls the captured chain progressively, running `before` outermost-first
for extents that were neither live at the invoke site nor popped by the
unwind. The common-prefix rule is exact: a transfer invoked inside a still-
live extent re-runs neither hook (same-form re-activation is a different
extent, by id, not by source position).

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test dynamic_wind_contract` | 12 passed: hook order and body value on the normal path; error escape runs exit hooks innermost-first with restart recovery observing the value; continuation escape + cross-form re-entry; nested re-entry outermost-first; common-prefix (same-extent invoke) re-runs neither hook; multi-shot re-establishes the extent per invocation; unwind-protect re-establishes in dynamic order; rooted extent survives a forced `(gc-collect)` and still re-enters; a `before` hook's error opens no extent; AST/meta surface rejects dynamic-wind with a typed error; arity enforced; wire roundtrip preserves winds | New contract file per WP-06 slice 2 |
| `cargo run -p zio-cli -- self-build --verify` | Stage 1/2/3 canonical wire bytes equal after the compiler gained `zc-dynamic-wind` (`[:dynamic-wind][:call 0][:end-dynamic-wind]`) and a duplicated `zc-call-cc` definition left from slice 1 was removed | Fixed point holds; the lowering is part of the bundle |
| `RUST_MIN_STACK=134217728 cargo test --workspace --all-features` | exit 0, 551 executed tests, 0 failed, 39 test binaries | CI-parity env (ci.yml sets the same RUST_MIN_STACK); all-features adds the feature-gated suites on top of the 419 default-feature tests. Without the env the self_hosting suite overflows the 2 MiB cargo test-thread stack under `--all-features` — a pre-existing tension with that file's "ordinary harness stack" header, recorded here rather than relitigated |
| `cargo test -p zio-core` | 419 passed, 0 failed (default features) | Slice-1 baseline plus the 12 dynamic-wind tests |
| `cargo build -p zio-core --all-features` (found broken, fixed) | E0425 in `src/wasm.rs` (`Gc` unimported) — WP-05's `Env`→`Gc<Env>` migration missed the feature-gated module because the default build never compiles it. Import added; `--all-features` now compiles | Pre-existing gap surfaced by this round's all-features gate; slice-1's recorded all-features count predates a runnable `--all-features` build |
| Dead-code cleanup alongside the slice | 33 compiler warnings removed (`cargo fix` unused imports, dead `Analysis::target`, dead `candidate_ctx`, unreachable non-Linux body in `isolation.rs` split by cfg); workspace builds warning-free | None of it changes behavior; `isolation.rs` keeps its typed non-Linux denial |
| `examples/manifest.tsv` marker audit | `[ERROR] disk full` is macros.zio's own `def-logger` demo output (`log-error "disk full"`), not a stale error — a comment was added to the manifest to stop the false alarm | Suspected-stale marker from the disk-full episode verified genuine |

Boundaries not claimed in this slice: MCP remote pause/resume (run-id/version/
expiry protocol design per WP-06), capture across a native Rust frame, and
serializing continuations (refused by the image format) — unchanged from
slice 1. Wind hooks are first-class heap values traced by the collector, but
no claim is made about hooks that themselves capture continuations beyond
what the re-entry contract pins.

## Session pause/resume acceptance (WP-06, slice 3: ADR-032 protocol) — 2026-11-07

WP-06's final slice: host-driven session pause/resume under ADR-032. A pause
is a freeze, not an unwind — the outermost loop's execution checkpoint
captures the whole frame chain and dynamic chain into a snapshot (the same
shape as a call-cc capture), drains the live chain into it, and returns
without running any handler, cleanup, or wind hook. The token protocol is
`(run_id, version, expires_at)`: single use, versioned per re-park, default
five-minute TTL (`SessionDefaults::pause_ttl`, disableable). Resume runs on
the session's own thread against the parked context — the same SourceMap,
the same budget (fuel continues; no refund), with the deadline window and
cancel token re-armed — finishes the captured form's rest, then continues
the source's remaining forms under the usual per-form semantics. Capture
only happens in the execution phase (the per-form loader closes the gate
around compilation) and only in the outermost loop; a request landing
inside a nested native call defers to the next outer checkpoint, and a
request landing before the run armed (during bootstrap) is consumed as
stale. MCP gains `pause` (addressed `SessionId + RunId`, cancel's
discipline) and `resume` (queued to the session worker); rejections are
typed at the run boundary.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test pause_resume_contract` | 10 passed: mid-run pause + resume completes; effects/output/budget continuity across the boundary (no output duplication, fuel monotone); re-pause versions the token and kills the old one; stale pre-arming request consumed; closed execution gate blocks capture (unit); expired token typed rejection and state drop; resume without a park typed; cancel during a parked run consumes the park; other runs work while parked; no-expiry configuration | Timing tests size the loop to ~18 s in the debug build against a 1 s pause request; the bootstrap window (~250 ms) is why the request sleeps past arming |
| `cargo test -p zio-mcp --test mcp_contract` | 8 passed, including the real stdio round trip: pause the in-flight eval, receive the paused handle (token/version/ttl) in its envelope, resume with the token, completed envelope back on the same session; plus typed rejections (no parked run, delivered run id) | Six tools became eight; resume rejections are run-boundary envelope errors, not protocol errors |
| `cargo run -p zio-cli -- self-build --verify` | Stage 1/2/3 canonical wire bytes equal | The engine/loader changes do not touch the compiler bundle |
| `RUST_MIN_STACK=134217728 cargo test --workspace --all-features` | exit 0, 563 executed tests, 0 failed — 551 from slice 2's baseline + 10 pause/resume contract + 2 MCP wire tests | CI-parity env as in slice 2 |
| Engine wiring found while testing | `EvalContext` did not override the `EvalRuntime::observation` trait method — the VM's capture checkpoint initially read the inert shared port and never saw the armed request. Fixed with a trait-level `pause_request` (default `None`), overridden to read the runtime's own port; cancel was unaffected because it flows through `spend` | The trait split (EvalRuntime/EvalEngine) is why the field and the port diverge |
| `toolchain_contract` error classification | E0004 for the new `EvalError::Paused` — arm added mirroring `ContinuationTransfer` | Same pattern as slice 1's variant addition |

Boundaries not claimed in this slice: no cross-process pause migration
(tokens are unknown after a server restart; the snapshot is never
serialized — the image format refuses it), no hook runs on pause or resume,
no claim about non-reentrant native calls beyond deferral, fuel is not
refunded by a pause. With this slice WP-06 is complete: local call-cc
(slice 1), dynamic-wind (slice 2), and session pause/resume (slice 3).

## Exact big-integer acceptance (ADR-028 细则: arbitrary precision enters the value representation) — 2026-11-07

The gate ADR-031 named — "exact big integers enter the value representation
after the heap migration settles" — is open, and this round delivers the
细则 amendment ADR-028 asked for. A literal with integer syntax beyond the
machine range now produces the exact value the program wrote (the WP-01
rejection was the transition policy); two readers agree. Arithmetic is
contagious (any bigint operand → bigint result), two machine integers keep
their checked contract with no silent widening, division/remainder truncate
toward zero like the machine contract, ordering and `=`/`eqv?`/`equal?`
compare exact integers numerically across widths, and the exact/inexact
boundary is a typed refusal in both arithmetic and ordering. The JSON
profile stays symmetric with `json-parse` (exact within i64, typed refusal
beyond), and wire/image carry decimal text so round trips keep every digit.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test bigint_contract` | 9 passed: literal precision (2^100, negatives) with in-range staying machine; exact contagious arithmetic + pure-i64 overflow still typed + bigint×float refused; truncated division/remainder + division by zero; cross-width exact comparison/equality; eqv?/equal? numeric on exact integers; wire roundtrip; image roundtrip as a root; JSON profile symmetry; the AST surface reads the same exact literal via `interpreter::eval_source` | `num-bigint` 0.4 + `num-traits` added as dependencies; no new literal syntax, no rationals, no machine-int auto-promotion (ADR-028 unadopted list unchanged) |
| Full-chain smoke via the CLI | `(def big 99999999999999999999999999)` … arithmetic/mod/comparison all exact through the compiled VM path | Same values through read → compile → constant table → wire → VM |
| `RUST_MIN_STACK=134217728 cargo test --workspace --all-features` | exit 0, 572 executed tests, 0 failed (563 from the slice-3 baseline + 9 bigint contract) | The WP-01 transition contract flipped per the 细则: `integer_syntax_beyond_i64_is_refused_not_approximated` → `..._is_exact_not_approximated`, asserting the exact digits it used to refuse |
| Pre-existing defect found and recorded, not fixed | `(require '[zio.interpreter :as zi])` — the quoted-vector sugar never worked (`do_require` receives the quote list); two AST-rejection contracts passed on "any error counts". Both contracts (and the bigint one) now reach the interpreter via `interpreter::eval_source` directly | The require sugar is WP-07 (module/package surface) territory; recorded in the baseline |

## Names and imports acceptance (WP-07, slice 1: ADR-024 细则 first layer) — 2026-11-07

WP-07 opens design-first: the ADR-024 细则 (names and imports) is adopted
in `docs/adrs.md` and then implemented to match. Qualified names
(`pkg/path/name`, one `/`, dotted package part) resolve lexically-first
against loaded modules' explicit exports only; the qualified channel is
live (re-resolved per evaluation, re-registration visible immediately)
while `:refer` installs value snapshots. Import collisions are typed:
installing a name over an owned binding errors naming both sources, a
re-require of the same module refreshes idempotently, and a local `def`
after an import replaces the referral — subsequent re-requires then skip
it instead of overwriting (the asymmetry and its rationale are recorded in
the 细则). The `(require '[mod :as a :refer [x]])` spec sugar — the
pre-existing defect recorded in the big-integer slice — is fixed. A
require of a still-defining module (including self-reference) is a typed
circular error instead of a loader miss. The per-env import ledger rides
through image encode/restore as an optional `imports` map on env nodes.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test package_contract` | 12 passed: same spelling in different modules resolves distinctly; unexported invisible to both channels; cross-module import conflict typed (names both sources); import-over-local-def typed; re-require idempotent; def-after-import shadows and re-require respects it (qualified sees the module's value); alias map + alias conflicts (import and local); spec sugar (quoted list, bare vector) + quoted bare symbol rejected; live qualified vs snapshot refer across re-registration; definition-time circular typed; inherited-builtin shadowing carve-out; import ledger image round trip + corrupt ledger typed rejection | Contract source is the 细则 text itself; each test pins one observable |
| Existing consumers stayed green | `vm_loader_contract` (incl. `require_refer_may_shadow_frontend_globals` — builtins live in the base env, so inherited names are not owned and the carve-out preserves the pinned behavior), `runtime_contract`, CLI `modules` all pass unchanged | The conflict rule is scoped to owned bindings by design |
| `RUST_MIN_STACK=134217728 cargo test --workspace --all-features` | exit 0, 584 executed tests, 0 failed (572 from the big-integer baseline + 12 package contract) | CI-parity env as in prior slices |
| `cargo run -p zio-cli -- self-build --verify` | Stage 1/2/3 canonical wire bytes equal | `require` lowering to `:metadata` unchanged; the sugar is parsed by the shared `do_require` at runtime |
| Session semantics noted while testing | `Session::eval` builds a fresh context per call (each block an independent program, as the book states) — module registrations do not persist across evals; cross-eval state flows through file loading or images, not implicit session state | Recorded in the baseline slice section |

Boundaries not claimed in this slice: no first-class Package object, no
interned symbol identity (symbol identity remains spelling-based,
`a/x`/`b/x` distinct by resolution), no macro-phase name-resolution
migration, `defpackage` stays a transition stub (the 细则 explicitly does
not upgrade it this slice), and the `required`-set half of the ledger is
not persisted separately (restore re-derives it from provenance marks).

## First-class package acceptance (WP-07, slice 2: ADR-024 细则 2) — 2026-11-07

The slice-1 boundary said the first-class Package object is a later
slice; this round delivers it with the same design-first discipline.
细则 2 in `docs/adrs.md` adopts: packages as Gc heap identities
(`Value::Package`, cycles through the use list are collectable, equality
by cell), packages hold symbol-visibility identity only (no binding
values), `defpackage` upgraded from the transition stub to a real
declaration (zio keyword clauses; the old CL list-clause stub is not
kept), re-declaration mints a NEW identity carrying the interned set
over (module re-registration discipline), `package-lookup` visibility
(own shadows inherited, multi-source inheritance is a typed ambiguity),
and image identity nodes (one node per package, use cycles close,
restored packages register under their names).

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test package_contract` | 21 passed (12 slice-1 + 9 new): first-class identity + sorted exports + find miss; intern idempotent with the three statuses; export-requires-ownership typed; use/inherited with own shadowing (programmatic `package-use`); ambiguity typed naming both sources; dangling `:use` typed; redeclaration replaces sets, carries interns, mints a new identity (old object eqv?-itself, not the new registration); identities not structure + surface type errors; image round trip with a use cycle closing on single nodes, sets preserved, restored registration returning the restored cell | One test per 细则 2 observable; contract source is the adopted text |
| `defpackage` transition stub removed | The old `*packages*`/`*package-uses-N*` marker bindings are gone; the form returns the package value | Nothing consumed the stub (surveyed examples, libs, tests, assets — only the meta-circular evaluator has its own dormant copy, stage-0 surface) |
| End-to-end smoke via the CLI | `defpackage`/`find-package`/`intern`/`package-lookup`/`package-use` and the ambiguity/shadowing/identity observables through the compiled VM path | Same surface via `handle_metadata` for the self-hosted compiler's `:package` metadata |
| `RUST_MIN_STACK=134217728 cargo test --workspace --all-features` | exit 0, 593 executed tests, 0 failed (584 from slice 1 + 9 new package tests) | Honest rerun without pipe masking (the grep-pipeline exit-code trap again avoided) |
| `cargo run -p zio-cli -- self-build --verify` | Stage 1/2/3 canonical wire bytes equal | Package values cannot appear in compile-time constants; no compiler-bundle change |

Boundaries not claimed in this slice: no current-package dynamic context
(reader still reads unqualified symbols by spelling, no `in-package`), no
macro-phase name-resolution integration, no package↔module resolution
linkage, no rename/delete-package management surface, packages do not
hold bindings and do not download dependencies (ADR-024). The
meta-circular evaluator's defpackage stub is dormant stage-0 mechanism,
not a second semantic surface.

## Current-package context and macro-phase acceptance (WP-07, slice 3: ADR-024 细则 3 — WP-07 closeout) — 2026-11-08

The last named behaviors of WP-07's acceptance list land as 细则 3: the
current-package dynamic context (`in-package` / `current-package`, with
one-argument `intern` defaulting to it; explicit package arguments always
win; no current package is a typed error naming the remedy) and the
macro-phase name-resolution contract. The context does NOT participate in
reading or value resolution — the 细则 1 spelling-identity boundary
stands, and symbols-carrying-packages is explicitly recorded as a future
full-chain change requiring a new 细则. The macro-phase behavior (a
module-defined macro's body resolves free names in the defining
environment — module-internal names visible even unexported; a consumer's
same-named binding does not leak into the macro body) was verified by
experiment to already hold; this slice pins it in the contract suite.
The delegation macro gained the defining/package/current-package method
groups (third instance of the trait-default-port trap).

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test package_contract` | 26 passed (+5): current-package switch/query/one-arg intern; typed errors (no current package names the remedy, unregistered in-package); explicit package argument beats the context; module macro body resolves in the defining env (mod:x against a consumer's user:x); module-defined macros expand for consumers end to end | Each test pins one 细则 3 observable; the macro-phase tests pin pre-existing behavior that had no contract |
| `RUST_MIN_STACK=134217728 cargo test --workspace --all-features` | exit 0, 598 executed tests, 0 failed (593 from slice 2 + 5 new) | Honest rerun; 54 test binaries |
| `cargo run -p zio-cli -- self-build --verify` | Stage 1/2/3 canonical wire bytes equal | `in-package`/`current-package` are ordinary natives — no compiler-bundle change; evaluator.zio's keyword-clause defpackage parse landed in slice 2 |
| Consumer migration check | No consumer depended on the removed stub (`*packages*` markers, CL-list clauses): assets, examples, libs, and CLI module tests all green in the same regression | The meta surface shares the real package system since slice 2's evaluator.zio fix |

WP-07 is complete by the work package's own exit criterion — a language
name system, not just a Rust struct: package identity and visibility,
module loading and exports, qualified names, import
conflict/idempotence/shadowing, alias, spec sugar, circularity policy,
image identity, current-package context, and macro-phase resolution each
have a contract test. Not done, and requiring a new 细则 first: symbols
carrying package identity through reader/wire/image (the reading side of
ADR-024's "参与读取").

## zioge campaign P1/P2/P5-s1 acceptance (ADR-045/046/047) — 2026-11-17

The 0.7 zioge campaign's first three implementation slices landed on
`feat/zioge-live-exploration`: P0 froze the contracts (ADR-045～048,
`docs/design/zioge.org`, `docs/design/exploration.org`), P1 delivered the
zioge container and closed the snapshot gaps, P2 delivered the unified
I/O resource layer, and P5-s1 retired the `doc:` prefix under the frozen
doc contract. Acceptance details live in
`plan/history/2026-11-17-zioge-p1-p2-acceptance.md`.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test archive_contract` | 13 passed: deterministic byte-identical archives, frozen path rules (NFC/case/reserved/drive/dot-segment) enforced at write and read, per-entry byte budget, compression-ratio bomb rejection (100×), symlink and unknown-method fail-closed, stable sha256 | Ratio cap and entry budgets are the frozen defaults; per-caller limits are injectable |
| `cargo test -p zio-core --test zioge_contract` | 11 passed: container roundtrip preserves closure behavior; manifest emit→parse fixed point; tampered snapshot bytes rejected on digest; kind env/app × entry consistency both directions; runtime compatibility is major.minor (ADR-045 决定 5), replacing the exact-string gate; unnamed compiled functions restore by `fn_index`; compiled macros restore compiled (previously a guaranteed `malformed reference` failure — real defect fixed); legacy `zio-image` graph codec unchanged inside the container | CLI still writes/consumes the legacy `.zio-image` surface until P4's command switchover |
| `cargo test -p zio-core --test vfs_contract` + `cargo test -p zio-host --test mount_contract` | 24 + 4 passed: byte files round-trip (PNG header sequence), mirror hit = bytes, mirror miss = nonexistent (never a host fallback — pinned against a real host file), write to a mount = typed `ReadOnlyPath` regardless of entry existence, quota covers text+byte writes, resource reads need no FileRead while host reads do, `require` never loads code from the mirror mount, mount matching is segment-bounded | Host-side `external_mounts` maps granted dirs as mounts; non-NFC granted spellings are rejected by the path rules (launcher must grant NFC) |
| `cargo test -p zio-core --test query_contract` + `--test stdlib_surface_contract` | 26 + 43 passed after P5-s1: `#+DOC_FORMAT:` file header (org default, markdown declaration, block-level override, unknown value = typed error with span), describe map gains `:doc-format` (natives/special forms: nil), `doc:` prefix retired to a plain-comment synonym (force-include removed) | Markdown is declaration/strip/propagate only — fenced-code body semantics belong to the DocRecord model and are NOT claimed |
| Full migration comparison (P5-s1) | 326 symbol doc texts, documentation status, and example texts byte-identical before vs after the 631-place `;; doc:` retirement; only example source line numbers +1 from core.zio's new format-header line | Self-build `--verify` exit 0 on the migrated assets; std-core site reference page 15→78 symbols (defun extraction gap fixed) |
| `RUST_MIN_STACK=134217728 cargo test --workspace --all-features --exclude zio-lang` | exit 0, 73 suites / 903 passed / 0 failed (P1 gate); merged P1+P2+P5 tree gate rerun recorded in the acceptance file | `zio-lang` excluded: pre-existing pyo3/libpython link gap on this machine (reproduced at e8f4fa0, pre-campaign); maturin release path unaffected; fix belongs to the release work package |
| `tools/project-status.sh` regenerated | 10 crates / 948 tests / 151 natives / 46 special forms, `--check` ok | +24 tests (P1 contracts), +4 natives (`slurp-bytes`, `spit-bytes`, `resource-slurp`, `resource-list`), +28 (P2 vfs 24 + mount 4) |

Not done and honestly pending: P1c (image-carried doc metadata, waits for
the P5 extractor contract to settle — now unblocked), P3 external
contract providers (SQLite/PostgreSQL), P4 lifecycle commands
(`check`/`prepare`/`convert`, bundle→zioge payload switch), and the
P5-s2 single-authority exporter (blocked on per-file module-entry
surface: only 2/10 libs files currently carry module entries).

## zioge campaign P3/P4 acceptance (ADR-045/046) — 2026-11-17

P3 delivered the external-contract layer and P4 the lifecycle commands, both
verified by the main session (range check + independent gate reruns) before
merge. Full evidence: `plan/history/2026-11-17-zioge-p3-p4-acceptance.md`.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test external_contract` + `cargo test -p zio-host --test provider_contract` | 12 + 25 passed: typed `:external` entries (five kinds, restricted field tables, unknown kind/field/id fail-closed), bindings files as restricted Zio data, env whitelist injection, archive digest+safe-unpack mount, opaque secret/public-key handles (image save refuses with object path), SQLite READ_ONLY three-state checks, PostgreSQL BEGIN READ ONLY with credential redaction; same image bound to two environments end to end | PostgreSQL real-instance integration NOT run: docker blob CDN unreachable in this network (fixture skips after a bounded wait, honestly reported); until then the §12 database row's PostgreSQL side is not marked done |
| `RUST_MIN_STACK=134217728 cargo test -p zio-cli --test image_lifecycle_contract` | 18 passed: check three-state listing with zero staging residue, prepare plan-first + idempotence + `--authorize-destructive` byte-unchanged refusal, run fail-closed without preparing, restore hooks (depends before order, 1M-step budget each, failure = not-ready + reverse cleanup), no half-ready artifacts pinned against real SQLite files, two-binding discrimination, credential redaction | Hook wall-clock timeout not delivered (step budget only); prepare seeds SQLite only; CLI `image save` has no --kind/--entry/--hooks flags (SaveSpec API assembles those, run consumes them) |
| `bash tools/smoke-toolchain-artifacts.sh` | exit 0 with the full chain on `.zioge` (save→inspect→run→canary→grant→compile→native/wasi bundle) plus a legacy-boundary section (legacy save → run refuses with convert guidance → convert → run) | `zio-image` format string survives only as the wire graph identity, conversion-boundary text and legacy contract assertions |
| 17-step end-to-end lifecycle chain (agent-run, main session reviewed) | save → inspect → check A (missing db → typed failure) → prepare A → prepare A idempotent → check A ready → check B → run --eval → archive mount read → run fail-closed (store never created) → legacy boundary → convert → build → standalone bundle run | Caught and fixed a real defect: prepare with an undeclared marker column left a half-built database — now a plan-time rejection plus failure cleanup (contract item 18) |

## zioge campaign P6 acceptance (ADR-047/048) — 2026-11-17

P6-a delivered the site content graph and P6-b the experiment execution
protocol, both verified by the main session (range check + independent gate
reruns + an independent negative-injection spot check) before merge. Full
evidence: `plan/history/2026-11-17-zioge-p6-acceptance.md`.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `node apps/site/scripts/build-concepts-graph.mjs` | exit 0: 7 concepts (18 files), edges v1:7 v2:8, 3 experiments, 1 mapping; rerun is byte-identical on the tracked `public/data/concepts-graph.json` | Independent negative injection (dangling `prerequisite: ghost-concept-xyz`) → 5 typed errors, exit 1; restored → exit 0. Agent rounds also covered cycles and duplicate IDs (all exit 1) |
| `cargo test -p zio-core --test experiment_contract` | 21 passed: seed/mirror initial environments (mutually exclusive, mirror roots bound by name without running the entry), steps share one persistent context, sessions isolated (workspace + observation history), reset rebuilds via the same assembly path, closed-session typed refusal, observation revision marker + double truncation flags, per-step budgets (fuel/wall-clock/output/depth + quota), capability denial never falls back to the host FS | Failed steps do not advance the revision and partial side effects are not rolled back — reset is the only recovery (recorded, not dressed up as transactional) |
| `cargo test -p zio-host --test runner_contract` | 17 passed: one session = one `zio-experiment-runner` child (setpgid process group, rlimits CPU/NPROC/NOFILE/CORE, env_clear zero whitelist, NDJSON frame caps, lifetime monitor group-kill); fault injection 5/5 — fuel-less infinite loop killed by the 4s lifetime monitor (`TimedOut`), `RLIMIT_CPU=1s` → SIGXCPU (`ProcessDied`+signal), host cancel → group SIGKILL (`Cancelled`+signal 9, subsequent run → typed `SessionDead`), 8MB observation payload stopped by frame/output caps (`OutputCap`), peer exit(2) → structured `ProcessDied` (no panic); `/usr/bin/env` proves main-process env is invisible | RLIMIT_AS/OOM contract is Linux-only (`#[cfg]`); macOS documents the platform gap (CPU rlimit + lifetime as backstop) and the Linux injection has not been run yet |
| `cargo test -p zio-mcp --test mcp_contract` | 15 passed: seven experiment tools (describe/create_session/run/observe/cancel/reset/close) all execute through the restricted runner child; run on a worker thread so cancel is reachable; runner binary located via `ZIO_EXPERIMENT_RUNNER` or sibling path — missing is a typed error, never a silent fallback | `seed_image` accepts a client-provided path (local stdio: client = launcher trust domain, runner side read-only + container-validated); the trusted-image whitelist must close before P7A remote transport |
| Three core experiments executable end to end (plan §7.2) | closure sharing/isolation (shared cell across steps, two sessions do not interfere, reset returns the exact initial value 5, process-level isolation same-proof), macro redefinition takes effect (macroexpand + eval both go through the new expander, reset removes the macro), capability denial (session level + inside the process jail, grant works, no host-FS fallback) | Browser-side Web Worker execution belongs to the P8/P9 frontend slices; P6-b delivers the server-side restricted session |
| Concept/example CLI probes (P6-a, agent-run against the same-baseline ea0a6a7 CLI, read-only) | 48/48 blocks pass (stdout/expected-output compared per block); capability-denial full command sequence re-run fresh (save → caps eval → zero-grant refusal → granted success) | Concepts content is human-reviewed, not placeholder; `(language-capabilities)` map print order is not a language guarantee (docs note it, examples use `get`) |

## zioge campaign P7-0 acceptance (ADR-049) — 2026-11-17

P7-0 gives every artifact the ability to state which build produced it:
the CLI binary, the bundle payloads (native / browser / WASI), the WASM
engine, the npm package and the site all carry one stamp shape
(`name/version/commit/ref/build_time/target/profile/dirty`). It is the
precondition for P7-d, where HTML, WASM, scripts, indexes and experiment
baselines must bind to one digest — a binding needs an identity inside the
artifact, not one the server infers. Full evidence:
`plan/history/2026-11-17-zioge-p7-0-acceptance.md`.

| Executed check | Observed result | Boundary |
| --- | --- | --- |
| `cargo test -p zio-core --test build_contract` | 8 passed: one stamp shape across artifacts; an unstamped build reads `dev` in every field it cannot know (never a fabricated hash or timestamp); the JSON document is the CLI's `zio version --json` shape and parses; a bundle payload carries the stamp through encode/decode; a payload written before the stamp existed still decodes and runs; epoch→ISO-8601 cross-checked against `date -u -r` and Python | The compile-time stamp is what the pipeline injected; gaps are filled at build time from the working tree. A pipeline stamp is never overwritten |
| `cargo test -p zio-cli --test bundle_contract` | 12 passed (2 new): a real `zio build` native app carries its provenance (version matches the workspace, commit is a hash or the placeholder, build time is ISO-8601 or the placeholder); with `SOURCE_DATE_EPOCH` fixed, two builds agree on their build time | The stamp makes a locally rebuilt bundle differ byte-wise from the previous one (the time moves). Reproducible builds require `SOURCE_DATE_EPOCH`; the release pipeline injects `ZIO_BUILD_TIME` |
| `bun run check:build-info` (site) + `node contribs/node/zio-core/build-info.test.mjs` (npm) | site 6 contract checks + npm 10 tests pass: contract fields present, version equals the workspace version, build time matches the ISO-8601 shape, `ZIO_BUILD_TIME` beats `SOURCE_DATE_EPOCH` beats the commit time, an illegal `ZIO_BUILD_COMMIT` never becomes a fake hash, an unjudgeable tree is `dirty=dev` not `dirty=false`, the footer reads `ref` (not the old `branch` key) and compares explicitly against `"dev"` instead of testing truthiness, both sides read the same facts from the same tree | The identity file itself is a build output, not a build input: rewriting it does not make the tree dirty (otherwise regenerating it twice would flip the state and every published identity would say `dirty=true`) |
| `bun run build` | exit 0, 427 pages built; the built footer shows `文档对应此构建 · v0.6.0 · 开发版`, `分支：feat/zioge-live-exploration`, `commit a84a09dd`, `构建：2026-11-17T15:59:26Z` | A field at the `dev` placeholder is not rendered at all — no `null`, no empty label, no `dev` printed to the reader |
| `cargo check -p zio-core --target wasm32-unknown-unknown --features wasm` | exit 0: the WASM engine exposes `build_info()` and reads its stamp out of the module itself | The engine's stamp is compile-time: `tools/build-wasm.sh` derives it from the tree, the release pipeline injects the exact values |
| Release flow (`.github/workflows/release.yml`, `ci.yml`) | the npm job now stamps the build, injects the provenance into the WASM build, generates `build-info.json` and copies it into the staged package; `ci.yml` runs the identity contract in the npm-packages job | Without the copy step a published package would carry no identity of its own — the gap the agent's report found and this slice closes |
