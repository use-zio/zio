// Sitewide persistent REPL dock. Collapsed by default; expands to a terminal
// card fixed above the dock. Shares the single page engine session with all
// interactive doc blocks (zio-session.ts) — definitions flow both ways.

import { run } from './zio-session';

const HISTORY_KEY = 'zt-repl-history';
const MAX_LOG_ENTRIES = 300;

let history: string[] = [];
try {
  history = JSON.parse(sessionStorage.getItem(HISTORY_KEY) ?? '') ?? [];
} catch { history = []; }
let historyIndex = history.length;

function appendLog(log: HTMLElement, text: string, kind: 'input' | 'output' | 'error') {
  const line = document.createElement('div');
  line.className = `zio-repl-line zio-repl-${kind}`;
  line.textContent = text;
  log.appendChild(line);
  while (log.childElementCount > MAX_LOG_ENTRIES) log.firstElementChild?.remove();
  log.scrollTop = log.scrollHeight;
}

function boot() {
  if (document.getElementById('zio-repl-dock')) return;
  const dock = document.createElement('div');
  dock.id = 'zio-repl-dock';
  dock.innerHTML = `
    <button type="button" class="zio-repl-pill" id="zio-repl-toggle" aria-expanded="false">
      <span class="zio-repl-pulse" aria-hidden="true"></span>REPL
    </button>
    <section class="zio-repl-panel" id="zio-repl-panel" hidden aria-label="Zio 常驻 REPL">
      <header class="zio-repl-header">
        <span class="zio-repl-title">Zio 常驻 REPL · 与页面代码块共享同一会话</span>
        <span class="zio-repl-status" id="zio-repl-status"></span>
        <button type="button" class="zio-block-btn" id="zio-repl-clear">清空输出</button>
        <button type="button" class="zio-block-btn" id="zio-repl-collapse">收起 ✕</button>
      </header>
      <div class="zio-repl-log" id="zio-repl-log" role="log" aria-live="polite"></div>
      <form class="zio-repl-entry" id="zio-repl-form">
        <textarea id="zio-repl-input" rows="1" spellcheck="false"
          placeholder="zio> 输入表达式，Enter 执行（Shift+Enter 换行）"></textarea>
        <button type="submit" class="zio-block-btn zio-block-run" id="zio-repl-run">执行</button>
      </form>
    </section>`;
  document.body.appendChild(dock);

  const panel = dock.querySelector<HTMLElement>('#zio-repl-panel')!;
  const log = dock.querySelector<HTMLElement>('#zio-repl-log')!;
  const input = dock.querySelector<HTMLTextAreaElement>('#zio-repl-input')!;
  const statusEl = dock.querySelector<HTMLElement>('#zio-repl-status')!;
  const toggle = dock.querySelector<HTMLButtonElement>('#zio-repl-toggle')!;

  const open = () => {
    panel.hidden = false;
    toggle.setAttribute('aria-expanded', 'true');
    input.focus();
  };
  const close = () => {
    panel.hidden = true;
    toggle.setAttribute('aria-expanded', 'false');
  };
  toggle.addEventListener('click', () => (panel.hidden ? open() : close()));
  dock.querySelector('#zio-repl-collapse')!.addEventListener('click', close);
  dock.querySelector('#zio-repl-clear')!.addEventListener('click', () => (log.textContent = ''));

  let executing = false;
  async function submit() {
    const source = input.value.trim();
    if (!source || executing) return;
    executing = true;
    input.value = '';
    history.push(source);
    historyIndex = history.length;
    try { sessionStorage.setItem(HISTORY_KEY, JSON.stringify(history.slice(-100))); } catch { /* 忽略 */ }
    appendLog(log, `zio> ${source}`, 'input');
    statusEl.textContent = '执行中…';
    const result = await run(source, 30_000);
    executing = false;
    statusEl.textContent = '';
    if (result.output) appendLog(log, result.output, 'output');
    if (result.truncated) appendLog(log, '[输出已截断]', 'error');
    if (result.ok) appendLog(log, `=> ${result.value ?? 'nil'}`, 'output');
    else appendLog(log, `Error: ${result.error ?? '未知错误'}`, 'error');
    if (result.reset) appendLog(log, '[共享会话已重置]', 'error');
  }

  dock.querySelector('#zio-repl-form')!.addEventListener('submit', (event) => {
    event.preventDefault();
    submit();
  });
  input.addEventListener('keydown', (event) => {
    if (event.key === 'Enter' && !event.shiftKey) {
      event.preventDefault();
      submit();
      return;
    }
    if (event.key === 'ArrowUp' && !input.value.includes('\n') && history.length > 0) {
      event.preventDefault();
      historyIndex = Math.max(0, historyIndex - 1);
      input.value = history[historyIndex] ?? '';
      return;
    }
    if (event.key === 'ArrowDown' && !input.value.includes('\n') && history.length > 0) {
      event.preventDefault();
      historyIndex = Math.min(history.length, historyIndex + 1);
      input.value = history[historyIndex] ?? '';
    }
  });
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', boot, { once: true });
} else {
  boot();
}
