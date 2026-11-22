import { loadEngine, type ZioSession } from '../lib/engine.js';

// A Worker keeps a non-terminating program off the page's UI thread. It is
// not a security sandbox: the browser engine exposes JS/Worker capabilities.
const send = globalThis.postMessage.bind(globalThis);
const outputLimit = 16_384;
let output = '';
let truncated = false;
let recording = false;

// Engine-side capture API (rebuilt wasm only; feature-detected per session):
// eval_capture(code) -> { value, output, error } — output is println/print
// captured by the engine, error marks failure. Absent on the current wasm
// bundle, so every call site falls back to plain eval().
type EvalCaptureSession = ZioSession & {
  eval_capture?(code: string): { value: string; output: string; error: boolean };
  // ADR-053 REPL history: the same capture shape, plus the *1/*2/*3/*e
  // history shift inside the session. Feature-detected per session like
  // eval_capture, so an older wasm bundle keeps working.
  eval_repl_capture?(code: string): { value: string; output: string; error: boolean };
};

function errorMessage(error: unknown) {
  let text = String(error);
  // wasm-bindgen JsValue errors stringify with an "Error: " prefix; strip it
  // so the zio-error envelope JSON parses.
  if (text.startsWith('Error: ')) text = text.slice(7);
  try {
    const envelope = JSON.parse(text);
    if (envelope?.kind === 'zio-error' && typeof envelope.message === 'string') return envelope.message;
  } catch { /* Non-envelope errors retain their original message. */ }
  return text;
}

function capture(...values: unknown[]) {
  if (!recording || truncated) return;
  const text = values.map(String).join(' ') + '\n';
  const remaining = outputLimit - output.length;
  output += text.slice(0, remaining);
  truncated = text.length > remaining;
}
console.log = capture;
console.info = capture;
console.warn = capture;
console.error = capture;

// Merge the engine's println capture with whatever reached the hijacked
// console (js/console-log from user code). When the wasm forwards println!
// to console.log, the two captures repeat the same lines — drop console
// lines the engine output already covers; otherwise concatenate both.
function mergeOutputs(engineOutput: string, consoleOutput: string): string {
  const a = (engineOutput ?? '').replace(/\n$/, '');
  const b = (consoleOutput ?? '').replace(/\n$/, '');
  if (!a) return b;
  if (!b) return a;
  const aLines = a.split('\n');
  const seen = new Set(aLines);
  const extra = b.split('\n').filter((line) => !seen.has(line));
  return extra.length === 0 ? a : [...aLines, ...extra].join('\n');
}

// Silent clamp: consumers render "[输出已截断]" from the truncated flag, so
// the marker must not be embedded in the output text itself.
function clamp(text: string): { text: string; truncated: boolean } {
  if (text.length <= outputLimit) return { text, truncated: false };
  return { text: text.slice(0, outputLimit), truncated: true };
}

loadEngine().then((engine) => {
  const session = engine as EvalCaptureSession;
  const evalCapture = typeof session.eval_capture === 'function' ? session.eval_capture.bind(session) : null;
  const evalReplCapture = typeof session.eval_repl_capture === 'function' ? session.eval_repl_capture.bind(session) : null;
  globalThis.onmessage = (event: MessageEvent<{ source: string; repl?: boolean }>) => {
    if (typeof event.data?.source !== 'string') return;
    output = '';
    truncated = false;
    recording = true;
    try {
      // The bottom REPL dock carries history (ADR-053); doc blocks and
      // program runs go through the plain capture so they never shift it.
      if (event.data.repl === true && evalReplCapture) {
        const result = evalReplCapture(event.data.source);
        const merged = mergeOutputs(result?.output ?? '', output);
        const out = clamp(merged);
        const error = result?.error === true;
        const rawValue = typeof result?.value === 'string' ? result.value : String(result?.value ?? '');
        if (error) {
          const message = rawValue.startsWith('Error:') ? rawValue.slice(7).trimStart() : rawValue;
          send({ type: 'error', message: message.slice(0, outputLimit), output: out.text, truncated: out.truncated || truncated });
        } else {
          const clippedValue = clamp(rawValue);
          send({ type: 'result', value: clippedValue.text, output: out.text, truncated: out.truncated || clippedValue.truncated || truncated });
        }
        return;
      }
      if (evalCapture) {
        // Preferred path: engine-side capture returns value/output/error in
        // one call. console capture still runs (js/console-log) and is merged
        // into the output the same way the consumers render it.
        const result = evalCapture(event.data.source);
        const merged = mergeOutputs(result?.output ?? '', output);
        const out = clamp(merged);
        const error = result?.error === true;
        const rawValue = typeof result?.value === 'string' ? result.value : String(result?.value ?? '');
        if (error) {
          const message = rawValue.startsWith('Error:') ? rawValue.slice(7).trimStart() : rawValue;
          send({ type: 'error', message: message.slice(0, outputLimit), output: out.text, truncated: out.truncated || truncated });
        } else {
          const clippedValue = clamp(rawValue);
          send({ type: 'result', value: clippedValue.text, output: out.text, truncated: out.truncated || clippedValue.truncated || truncated });
        }
        return;
      }
      // Fallback (current wasm): session.eval is the persistent REPL surface
      // (one Env across calls) — definitions made in a doc block are visible
      // in the bottom REPL and vice versa. eval reports failures as an
      // "Error: …" string rather than throwing, so the failure path is a
      // prefix check.
      const value = session.eval(event.data.source);
      if (typeof value === 'string' && value.startsWith('Error:')) {
        send({ type: 'error', message: value.slice(7).trimStart().slice(0, outputLimit), output, truncated });
      } else {
        const clipped = value.length > outputLimit ? `${value.slice(0, outputLimit)}\n[返回值已截断]` : value;
        send({ type: 'result', value: clipped, output, truncated });
      }
    } catch (error) {
      send({ type: 'error', message: errorMessage(error).slice(0, outputLimit), output, truncated });
    } finally {
      recording = false;
    }
  };
  send({ type: 'ready' });
}).catch((error) => {
  send({ type: 'load-error', message: errorMessage(error).slice(0, outputLimit) });
});
