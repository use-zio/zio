/* tslint:disable */
/* eslint-disable */

/**
 * Persistent REPL session: one Env + EvalContext across calls, so top-level
 * definitions survive between evaluations. `eval_zio` creates a fresh
 * environment per call and cannot do this.
 */
export class ZioSession {
    free(): void;
    [Symbol.dispose](): void;
    add_source(path: string, source: string): void;
    /**
     * Evaluate a Zio source string; returns the last value's repr, or an
     * `Error: ...` string on failure. State persists across calls.
     */
    eval(code: string): string;
    /**
     * Evaluate like `eval`, but return a JS record
     * `{ value: string, output: string, error: boolean }`: `value` is the
     * same last-value repr (or `Error: ...` string), `output` is the text
     * print/println emitted during *this* evaluation (println separates
     * lines with `\n`), and `error` marks an Error result. The console
     * mirror keeps running, so `eval` consumers are unaffected.
     */
    eval_capture(code: string): any;
    eval_json(source: string, name: string): string;
    /**
     * The REPL entry (ADR-053 历史变量): like `eval_capture`, plus the
     * history contract — a successful evaluation shifts `*3 ← *2 ←
     * *1 ← value`; a failure never shifts and records `*e` as the error
     * message. Doc-block and bundle evaluations keep using
     * `eval_capture`, so only the REPL dock carries history.
     */
    eval_repl_capture(code: string): any;
    eval_source(source: string, name: string): string;
    constructor();
    parse(source: string, name: string): string;
    /**
     * Run a bundle payload (the JSON record `zio build` emits) against
     * this session's authority. Returns the entry value; program output
     * goes to the console like any other browser run.
     */
    run_bundle(payload: string): string;
}

/**
 * The provenance of this WASM engine: version, source ref and build
 * time, as the same JSON document the CLI prints.
 *
 * A page that loads this engine can therefore show which build it is
 * running — the browser artifact states its own identity instead of
 * asking the server.
 */
export function build_info(): string;

/**
 * Public WASM Entrypoint: Evaluate a Zio source string and return its string representation.
 */
export function eval_zio(code: string): string;

export function parse_zio(source: string, name: string): string;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_ziosession_free: (a: number, b: number) => void;
    readonly build_info: (a: number) => void;
    readonly eval_zio: (a: number, b: number, c: number) => void;
    readonly parse_zio: (a: number, b: number, c: number, d: number, e: number) => void;
    readonly ziosession_add_source: (a: number, b: number, c: number, d: number, e: number, f: number) => void;
    readonly ziosession_eval: (a: number, b: number, c: number, d: number) => void;
    readonly ziosession_eval_capture: (a: number, b: number, c: number) => number;
    readonly ziosession_eval_json: (a: number, b: number, c: number, d: number, e: number, f: number) => void;
    readonly ziosession_eval_repl_capture: (a: number, b: number, c: number) => number;
    readonly ziosession_eval_source: (a: number, b: number, c: number, d: number, e: number, f: number) => void;
    readonly ziosession_new: (a: number) => void;
    readonly ziosession_parse: (a: number, b: number, c: number, d: number, e: number, f: number) => void;
    readonly ziosession_run_bundle: (a: number, b: number, c: number, d: number) => void;
    readonly __wbindgen_export: (a: number, b: number) => number;
    readonly __wbindgen_export2: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_export3: (a: number) => void;
    readonly __wbindgen_add_to_stack_pointer: (a: number) => number;
    readonly __wbindgen_export4: (a: number, b: number, c: number) => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
