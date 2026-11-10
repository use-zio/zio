import { loadEngine, type ZioSession } from '../lib/engine.js';

// A Worker keeps a non-terminating program off the page's UI thread. It is
// not a security sandbox: the browser engine exposes JS/Worker capabilities.
const send = globalThis.postMessage.bind(globalThis);
const outputLimit = 16_384;
let output = '';
let truncated = false;
let recording = false;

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

loadEngine().then((engine) => {
  const session = engine as ZioSession;
  globalThis.onmessage = (event: MessageEvent<{ source: string }>) => {
    if (typeof event.data?.source !== 'string') return;
    output = '';
    truncated = false;
    recording = true;
    try {
      // session.eval is the persistent REPL surface (one Env across calls) —
      // definitions made in a doc block are visible in the bottom REPL and
      // vice versa. eval reports failures as an "Error: …" string rather
      // than throwing, so the failure path is a prefix check.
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
