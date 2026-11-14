// Shared real WASM REPL for the homepage and dedicated language playground.

import { loadEngine } from './lib/engine.js';

let engine = null;

const presets = {
  basics: {
    lines: ['(defun square [x] (* x x))', '(square 7)'],
  },
  jseval: {
    lines: [
      '(js/eval "document.querySelector(\'.hero h1\').style.color = \'#00f2fe\'")',
      '(js/dom-set-text ".terminal-title" "⚡ Zio WASM Engine Active")',
      '(js/console-log "Hello from real Zio WASM engine!")',
    ],
  },
  syntax: {
    lines: [
      '(def x 1)',
      '(def y 2)',
      '(defmacro swap! (syntax-rules () (((swap! a b) (let [tmp a] (set! a b) (set! b tmp))))))',
      '(swap! x y)',
      '(list x y)',
    ],
  },
  zos: {
    lines: [
      '(defclass point () ((x :initarg :x) (y :initarg :y)))',
      '(def p (make-instance point :x 10 :y 20))',
      '(slot-value p :x)',
    ],
  },
  csp: {
    lines: [
      '(def c (chan 5))',
      '(send! c "hello agent")',
      '(recv! c)',
    ],
  },
  json: {
    lines: [
      '(json-stringify {:agent "ZioBot" :status :active})',
      '(json-parse "{\\"val\\": 42}")',
    ],
  },
};



function appendLine(outputEl, expr, result) {
  const line = document.createElement('div');
  line.className = 'terminal-line-group';
  const cmd = document.createElement('div');
  cmd.className = 'terminal-line';
  const prompt = document.createElement('span');
  prompt.className = 'prompt';
  prompt.textContent = 'zio>';
  const src = document.createElement('span');
  src.textContent = expr;
  cmd.append(prompt, src);
  const out = document.createElement('div');
  out.className = 'output';
  if (/^Error:/.test(result)) {
    out.classList.add('err');
    out.setAttribute('role', 'alert');
  }
  out.textContent = result; // textContent: engine output is untrusted
  line.append(cmd, out);
  outputEl.append(line);
  outputEl.scrollTop = outputEl.scrollHeight;
}

function evaluate(expr) {
  if (!engine) return 'WASM 引擎尚未就绪';
  try {
    return engine.eval(expr);
  } catch (err) {
    return `Error: ${err instanceof Error ? err.message : String(err)}`;
  }
}

function runPreset(key, outputEl) {
  const data = presets[key];
  if (!data) return;
  if (!engine) return;
  const inputEl = document.getElementById('repl-input');
  if (inputEl) inputEl.value = data.lines.join('\n');
  outputEl.replaceChildren();
  // A persistent ZioSession evaluates the whole editable program in order.
  const program = data.lines.join('\n');
  appendLine(outputEl, program, evaluate(program));
}

export function initRepl() {
  const outputEl = document.getElementById('repl-output');
  const inputEl = document.getElementById('repl-input');
  const badgeEl = document.getElementById('wasm-status-badge');
  const formEl = document.getElementById('repl-form');
  const runEl = document.getElementById('repl-run');
  if (!outputEl || !inputEl || !formEl || !runEl) return;
  const presetBtns = document.querySelectorAll('.preset-btn');

  presetBtns.forEach((btn) => {
    btn.addEventListener('click', () => {
      presetBtns.forEach((b) => b.classList.remove('active'));
      btn.classList.add('active');
      runPreset(btn.getAttribute('data-preset'), outputEl);
    });
  });

  formEl.addEventListener('submit', (e) => {
    e.preventDefault();
    const val = inputEl.value.trim();
    if (!val || !engine) return;
    appendLine(outputEl, val, evaluate(val));
    inputEl.focus();
  });
  inputEl.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      formEl.requestSubmit();
      return;
    }
    // Tab 缩进:编辑器的基本流畅度(插入两空格,Shift+Tab 反缩进当前行首)
    if (e.key === 'Tab') {
      e.preventDefault();
      const { selectionStart: s, selectionEnd: t, value } = inputEl;
      if (e.shiftKey) {
        const ls = value.lastIndexOf('\n', s - 1) + 1;
        const cut = value.slice(ls, ls + 2) === '  ' ? 2 : 0;
        if (cut) inputEl.setRangeText('', ls, ls + cut, 'select');
      } else {
        inputEl.setRangeText('  ', s, t, 'end');
      }
    }
  });
  const clearBtn = document.getElementById('repl-clear');
  if (clearBtn) clearBtn.addEventListener('click', () => { outputEl.replaceChildren(); inputEl.focus(); });

  loadEngine()
    .then((e) => {
      engine = e;
      if (badgeEl) {
        badgeEl.textContent = '⚡ 引擎就绪 · 真实 WASM (Rust + JS Interop)';
        badgeEl.classList.remove('is-loading');
        badgeEl.classList.add('is-live');
      }
      runEl.disabled = false;
      runEl.textContent = '执行 (Ctrl / ⌘ + Enter)';
      // 文档代码块「在 Playground 打开」:?code= 预填并立即执行(签名闭环)。
      let shared = null;
      try { shared = new URLSearchParams(location.search).get('code'); } catch (err) {}
      if (shared && shared.trim()) {
        inputEl.value = shared;
        outputEl.replaceChildren();
        appendLine(outputEl, shared, evaluate(shared));
        return;
      }
      runPreset('basics', outputEl);
    })
    .catch((err) => {
      console.error('WASM load failed:', err);
      if (badgeEl) {
        badgeEl.textContent = '引擎加载失败——刷新重试';
        badgeEl.classList.remove('is-loading');
        badgeEl.classList.add('is-failed');
      }
      runEl.textContent = '引擎不可用';
    });
}
