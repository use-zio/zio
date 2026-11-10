// Shared Zio engine session: ONE Worker per page shared by every interactive
// code block and the sitewide bottom REPL, so definitions made anywhere are
// visible everywhere ("共享实例"). Reuses the doc-worker message protocol.

export interface RunResult {
  ok: boolean;
  value?: string;
  error?: string;
  output: string;
  truncated?: boolean;
  reset: boolean; // true when the worker was recreated and the session lost its state
}

type Listener = (status: 'idle' | 'loading' | 'running') => void;

let worker: Worker | null = null;
let readyPromise: Promise<'ready' | 'load-error'> | null = null;
let inflight: {
  source: string;
  timer: number;
  resolve: (result: RunResult) => void;
} | null = null;
const listeners = new Set<Listener>();
let status: 'idle' | 'loading' | 'running' = 'idle';

function setStatus(next: 'idle' | 'loading' | 'running') {
  status = next;
  for (const listener of listeners) listener(next);
}

export function onSessionStatus(listener: Listener): () => void {
  listeners.add(listener);
  listener(status);
  return () => listeners.delete(listener);
}

export function sessionBusy(): boolean {
  return inflight !== null;
}

function spawn(): Promise<'ready' | 'load-error'> {
  setStatus('loading');
  return new Promise((resolve) => {
    const current = new Worker(new URL('./doc-worker.ts', import.meta.url), { type: 'module' });
    const loadTimer = window.setTimeout(() => {
      current.terminate();
      if (worker === current) worker = null;
      readyPromise = null;
      resolve('load-error');
    }, 15_000);
    current.onmessage = (event: MessageEvent) => {
      const message = event.data;
      if (message?.type === 'ready') {
        clearTimeout(loadTimer);
        // readyPromise stays resolved (not nulled): run() reuses the same
        // worker on every call — nulling it here made each run spawn a
        // fresh worker, which silently reset the shared session.
        setStatus('idle');
        resolve('ready');
      } else if (message?.type === 'load-error') {
        clearTimeout(loadTimer);
        current.terminate();
        if (worker === current) worker = null;
        readyPromise = null;
        setStatus('idle');
        resolve('load-error');
      } else if (message?.type === 'result' || message?.type === 'error') {
        if (worker !== current || !inflight) return;
        const pending = inflight;
        inflight = null;
        clearTimeout(pending.timer);
        setStatus('idle');
        pending.resolve({
          ok: message.type === 'result',
          value: message.value,
          error: message.message,
          output: typeof message.output === 'string' ? message.output : '',
          truncated: message.truncated === true,
          reset: false,
        });
      }
    };
    current.onerror = (event) => {
      event.preventDefault();
      clearTimeout(loadTimer);
      current.terminate();
      if (worker === current) worker = null;
      if (inflight) {
        const pending = inflight;
        inflight = null;
        setStatus('idle');
        pending.resolve({ ok: false, error: '执行环境异常，会话已重置。', output: '', reset: true });
      }
      resolve('load-error');
    };
    worker = current;
  });
}

function discardWorker() {
  worker?.terminate();
  worker = null;
  readyPromise = null;
  if (inflight) {
    const pending = inflight;
    inflight = null;
    setStatus('idle');
    pending.resolve({
      ok: false,
      error: '执行超时：共享会话已重置，此前定义的定义与数据已清空。',
      output: '',
      reset: true,
    });
  }
}

export async function run(source: string, timeoutMs = 10_000): Promise<RunResult> {
  if (!source.trim()) return { ok: true, value: '', output: '', reset: false };
  while (inflight) await new Promise((r) => setTimeout(r, 60));
  // One worker for the whole page: spawn only when none exists. The
  // resolved readyPromise is cached so every run reuses the same session.
  if (!worker) readyPromise = spawn();
  const state = await readyPromise;
  if (state === 'load-error') {
    return { ok: false, error: 'WASM 引擎加载失败；请检查网络后重试。', output: '', reset: true };
  }
  setStatus('running');
  return new Promise((resolve) => {
    const current = worker!;
    inflight = {
      source,
      timer: window.setTimeout(() => discardWorker(), timeoutMs),
      resolve,
    };
    current.postMessage({ source });
  });
}
