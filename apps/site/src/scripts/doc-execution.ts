import { createZioEditor, type ZioEditorHandle } from './zio-editor';

const INITIAL_SOURCE = '(defun square [x] (* x x))\n(square 7)';

function initDocExecution() {
  const panel = document.querySelector<HTMLElement>('#doc-execution');
  const form = document.querySelector<HTMLFormElement>('#doc-execution-form');
  const sourceHost = document.querySelector<HTMLElement>('#doc-execution-source');
  const output = document.querySelector<HTMLElement>('#doc-execution-output');
  const status = document.querySelector<HTMLElement>('#doc-execution-status');
  const run = document.querySelector<HTMLButtonElement>('#doc-execution-run');
  const stop = document.querySelector<HTMLButtonElement>('#doc-execution-stop');
  const reset = document.querySelector<HTMLButtonElement>('#doc-execution-reset');
  const timeout = document.querySelector<HTMLSelectElement>('#doc-execution-timeout');
  if (!panel || !form || !sourceHost || !output || !status || !run || !stop || !reset || !timeout) return;

  // 编辑面:CodeMirror(zio-editor)。Enter / Ctrl+⌘+Enter 执行,Shift+Enter 换行。
  const source: ZioEditorHandle = createZioEditor(sourceHost, {
    value: INITIAL_SOURCE,
    lineWrapping: true,
    minRows: 8,
    maxRows: 20,
    ariaLabel: 'Zio 源码（Enter 执行，Shift+Enter 换行）',
    onEnter: () => requestRun(),
  });

  let worker: Worker | null = null;
  let ready = false;
  let busy = false;
  let timer = 0;
  let pending = '';

  function show(text: string, error = false) {
    output!.textContent = text;
    output!.toggleAttribute('data-error', error);
  }

  function finish(message: string) {
    clearTimeout(timer);
    busy = false;
    run!.disabled = false;
    stop!.disabled = true;
    status!.textContent = message;
    panel!.setAttribute('aria-busy', 'false');
  }

  function discard(message: string) {
    worker?.terminate();
    worker = null;
    ready = false;
    pending = '';
    finish(message);
  }

  function execute() {
    const milliseconds = Math.min(5000, Math.max(1000, Number(timeout!.value) || 2000));
    status!.textContent = '正在 Worker 中执行；可停止，页面仍可操作。';
    timer = window.setTimeout(() => {
      discard('执行超时；Worker 已终止，会话已丢弃。可修改代码后重新运行。');
      show('TimedOut：超过执行时限，未返回结果。会话定义已清空。', true);
    }, milliseconds);
    worker!.postMessage({ source: pending });
    pending = '';
  }

  function requestRun() {
    if (busy) return;
    const program = source.getValue().trim();
    if (!program) { show('请先输入 Zio 程序。', true); return; }
    if (new TextEncoder().encode(program).length > 65_536) {
      show('源码超过 64 KiB；请缩小示例。', true);
      return;
    }
    pending = program;
    busy = true;
    run!.disabled = true;
    stop!.disabled = false;
    panel!.setAttribute('aria-busy', 'true');
    show('等待执行结果…');
    if (ready && worker) { execute(); return; }
    status!.textContent = '首次加载 WASM 引擎…';
    try {
      const current = // Bun.build 不改写 worker 说明符（new URL('./doc-worker.ts') 原样进产物
    // → 运行期 404，实测）。doc-worker.ts 本身是打包入口，产物名固定
    // doc-worker.js——按 zt-base 在运行时拼出真实 URL。Worker 内引擎的
    // 缓存击穿退化为 ?v=dev：doc-worker.js 与 wasm 都是 no-cache，正确性
    // 由 no-cache 重验保证。
    new Worker(`${(document.querySelector('meta[name="zt-base"]')?.getAttribute('content') ?? '').replace(/\/$/, '')}/_assets/doc-worker.js`, { type: 'module' });
      worker = current;
      timer = window.setTimeout(() => {
        discard('引擎加载超时；请检查网络并重试。');
        show('无法在 15 秒内加载 WASM 引擎。', true);
      }, 15_000);
      current.onmessage = (event) => {
        if (worker !== current) return;
        const message = event.data;
        if (message.type === 'ready') {
          clearTimeout(timer);
          ready = true;
          execute();
        } else if (message.type === 'load-error') {
          discard('WASM 引擎加载失败；可重试。');
          show(String(message.message), true);
        } else if (message.type === 'result' || message.type === 'error') {
          const log = typeof message.output === 'string' ? message.output : '';
          const clipped = message.truncated ? '\n[输出已截断]\n' : '';
          const result = message.type === 'error' ? `Error: ${message.message}` : `=> ${message.value}`;
          show(`${log}${clipped}${result}`, message.type === 'error');
          finish(message.type === 'error' ? '执行失败；会话仍保留，程序可能已有部分副作用。' : '执行完成；会话定义保留。');
        }
      };
      current.onerror = (event) => {
        if (worker !== current) return;
        event.preventDefault();
        discard('执行环境发生异常；会话已丢弃。');
        show(event.message || '无法启动 Worker。', true);
      };
    } catch (error) {
      discard('无法创建执行环境。');
      show(String(error), true);
    }
  }

  form.addEventListener('submit', (event) => { event.preventDefault(); requestRun(); });
  stop.addEventListener('click', () => {
    discard('已停止；Worker 和会话定义已丢弃。');
    show('Cancelled：已终止执行。', true);
  });
  reset.addEventListener('click', () => {
    discard('会话已重置；下次运行将创建新引擎实例。');
    show('会话已清空，编辑器内容保留。');
  });
  window.addEventListener('pagehide', () => discard('页面已离开，会话已释放。'));

  document.querySelectorAll<HTMLElement>([
    '.prose[data-zio-examples] pre.astro-code[data-language="zio"]',
    '.prose[data-zio-examples] pre.astro-code[data-language="lisp"]',
    '.prose[data-zio-examples] pre.astro-code[data-language="clojure"]',
    'pre[data-zio-example]',
  ].join(',')).forEach((pre) => {
    const code = pre.querySelector('code');
    if (!code || pre.closest('#doc-execution, [data-zio-signature], [data-zio-no-exec]')) return;
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'btn btn-secondary doc-explore-button';
    button.textContent = '在此探索';
    button.title = '载入 Browser WASM Worker 编辑器；不会自动执行，原生能力与规划语法不受支持';
    button.addEventListener('click', () => {
      if (busy) {
        status.textContent = '请先停止当前执行，再载入其他示例。';
        panel.scrollIntoView({ block: 'start' });
        return;
      }
      source.setValue(code.textContent ?? '');
      status.textContent = '示例已载入，尚未执行。可编辑后点击运行；请先核对宿主要求。';
      panel.scrollIntoView({ block: 'start' });
      source.focus();
    });
    pre.after(button);
  });
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', initDocExecution, { once: true });
} else {
  initDocExecution();
}
