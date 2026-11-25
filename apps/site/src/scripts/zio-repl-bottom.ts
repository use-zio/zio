// Sitewide persistent REPL dock. Collapsed by default; expands to a terminal
// card fixed above the dock. Shares the single page engine session with all
// interactive doc blocks (zio-session.ts) — definitions flow both ways.

import { run } from './zio-session';
import { createZioEditor } from './zio-editor';

const HISTORY_KEY = 'zt-repl-history';
const MAX_LOG_ENTRIES = 300;

let history: string[] = [];
try {
  history = JSON.parse(sessionStorage.getItem(HISTORY_KEY) ?? '') ?? [];
} catch { history = []; }
if (!Array.isArray(history)) history = [];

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
  // 悬浮定位写在 .zio-repl-dock 上：只有 id 的话容器会掉进文档流，排在页脚后面。
  dock.className = 'zio-repl-dock';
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
        <div id="zio-repl-input" aria-label="Zio 常驻 REPL 输入"></div>
        <button type="submit" class="zio-block-btn zio-block-run" id="zio-repl-run">执行</button>
      </form>
    </section>`;
  document.body.appendChild(dock);

  const panel = dock.querySelector<HTMLElement>('#zio-repl-panel')!;
  const log = dock.querySelector<HTMLElement>('#zio-repl-log')!;
  const inputHost = dock.querySelector<HTMLElement>('#zio-repl-input')!;
  const statusEl = dock.querySelector<HTMLElement>('#zio-repl-status')!;
  const toggle = dock.querySelector<HTMLButtonElement>('#zio-repl-toggle')!;

  const open = () => {
    panel.hidden = false;
    toggle.setAttribute('aria-expanded', 'true');
    editor.focus();
  };
  const close = () => {
    panel.hidden = true;
    toggle.setAttribute('aria-expanded', 'false');
  };
  toggle.addEventListener('click', () => (panel.hidden ? open() : close()));
  dock.querySelector('#zio-repl-collapse')!.addEventListener('click', close);
  dock.querySelector('#zio-repl-clear')!.addEventListener('click', () => (log.textContent = ''));

  let executing = false;
  // 历史仍由本模块持有(sessionStorage)。入栈统一走 pushHistory(裁剪 +
  // 连续重复去重):编辑器 Enter 提交前自动调用;「执行」按钮路径由 form
  // submit 监听器调用,两条路径都恰好入栈一次,submit 本身不再入栈。
  function pushHistory(entry: string) {
    const text = entry.trim();
    if (!text || history[history.length - 1] === text) return;
    history.push(text);
    if (history.length > 100) history = history.slice(-100);
    try { sessionStorage.setItem(HISTORY_KEY, JSON.stringify(history)); } catch { /* 忽略 */ }
  }

  async function submit() {
    const source = editor.getValue().trim();
    if (!source || executing) return;
    executing = true;
    editor.setValue('');
    appendLog(log, `zio> ${source}`, 'input');
    statusEl.textContent = '执行中…';
    // repl: true — this is the REPL surface; the engine shifts
    // *1/*2/*3/*e per ADR-053. Doc blocks keep plain run().
    const result = await run(source, 30_000, { repl: true });
    executing = false;
    statusEl.textContent = '';
    if (result.output) appendLog(log, result.output, 'output');
    if (result.truncated) appendLog(log, '[输出已截断]', 'error');
    if (result.ok) appendLog(log, `=> ${result.value ?? 'nil'}`, 'output');
    else appendLog(log, `Error: ${result.error ?? '未知错误'}`, 'error');
    if (result.reset) appendLog(log, '[共享会话已重置]', 'error');
  }

  const editor = createZioEditor(inputHost, {
    compact: true,
    lineWrapping: true,
    placeholder: 'zio> 输入表达式，Enter 执行（Shift+Enter 换行）',
    ariaLabel: 'Zio 常驻 REPL 输入（Enter 执行，Shift+Enter 换行，上下键翻历史）',
    onEnter: () => { void submit(); },
    history: {
      getHistory: () => history,
      pushHistory,
    },
  });

  dock.querySelector('#zio-repl-form')!.addEventListener('submit', (event) => {
    event.preventDefault();
    pushHistory(editor.getValue());
    void submit();
  });
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', boot, { once: true });
} else {
  boot();
}
