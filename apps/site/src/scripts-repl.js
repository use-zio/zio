// Shared real WASM REPL for the homepage and dedicated language playground.
// The editing surface is the shared CodeMirror editor (scripts/zio-editor.ts):
// Enter / Ctrl+⌘+Enter submit, Shift+Enter inserts a newline, Tab indents,
// and completions come from /data/symbols.json. The submission path is
// unchanged: everything funnels through the #repl-form submit handler.

import { loadEngine } from './lib/engine.js';
import { createZioEditor } from './scripts/zio-editor';

let engine = null;

const INITIAL_SOURCE = '(defun square (x) (* x x))\n(square 7)';

const presets = {
  basics: {
    lines: ['(defun square (x) (* x x))', '(square 7)'],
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
      '(defmacro swap! (syntax-rules () (((swap! a b) (let ((tmp a)) (set! a b) (set! b tmp))))))',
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

// Evaluate one program. Prefers the engine's eval_capture (println/print
// captured by the engine itself) when the rebuilt wasm exposes it; falls back
// to the plain eval() repr — output then stays empty (待 wasm 重建后生效).
function evaluate(expr) {
  if (!engine) return { value: 'WASM 引擎尚未就绪', output: '', error: false };
  try {
    if (typeof engine.eval_capture === 'function') {
      const r = engine.eval_capture(expr);
      const value = typeof r?.value === 'string' ? r.value : String(r?.value ?? '');
      const error = r?.error === true;
      return {
        value: error && !/^Error:/.test(value) ? `Error: ${value}` : value,
        output: typeof r?.output === 'string' ? r.output : '',
        error,
      };
    }
    const value = engine.eval(expr);
    return { value, output: '', error: typeof value === 'string' && /^Error:/.test(value) };
  } catch (err) {
    return { value: `Error: ${err instanceof Error ? err.message : String(err)}`, output: '', error: true };
  }
}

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
  // println/print 捕获先于返回值渲染,逐行进入输出区(textContent: 引擎输出不可信)。
  if (result.output) {
    const log = document.createElement('div');
    log.className = 'output';
    log.textContent = result.output.replace(/\n$/, '');
    line.append(log);
  }
  const out = document.createElement('div');
  out.className = 'output';
  if (result.error) {
    out.classList.add('err');
    out.setAttribute('role', 'alert');
  }
  out.textContent = result.value;
  line.append(cmd, out);
  outputEl.append(line);
  outputEl.scrollTop = outputEl.scrollHeight;
}

function runPreset(key, outputEl, editor) {
  const data = presets[key];
  if (!data) return;
  if (!engine) return;
  editor.setValue(data.lines.join('\n'));
  editor.focus();
  outputEl.replaceChildren();
  // A persistent ZioSession evaluates the whole editable program in order.
  const program = data.lines.join('\n');
  appendLine(outputEl, program, evaluate(program));
}

export function initRepl() {
  const outputEl = document.getElementById('repl-output');
  const hostEl = document.getElementById('repl-editor-host');
  const badgeEl = document.getElementById('wasm-status-badge');
  const formEl = document.getElementById('repl-form');
  const runEl = document.getElementById('repl-run');
  if (!outputEl || !hostEl || !formEl || !runEl) return;
  const presetBtns = document.querySelectorAll('.preset-btn');

  const studio = !!hostEl.closest('.repl-studio');
  const editor = createZioEditor(hostEl, {
    value: INITIAL_SOURCE,
    lineWrapping: true,
    minRows: studio ? 12 : 6,
    maxRows: studio ? 24 : 14,
    ariaLabel: 'Zio 源码（Enter 执行，Shift+Enter 换行，Tab 缩进）',
    // Enter 与旧 Ctrl / ⌘ + Enter 都落到同一个 form submit 路径。
    onEnter: () => formEl.requestSubmit(),
  });

  presetBtns.forEach((btn) => {
    btn.addEventListener('click', () => {
      presetBtns.forEach((b) => b.classList.remove('active'));
      btn.classList.add('active');
      runPreset(btn.getAttribute('data-preset'), outputEl, editor);
    });
  });

  formEl.addEventListener('submit', (e) => {
    e.preventDefault();
    const val = editor.getValue().trim();
    if (!val || !engine) return;
    appendLine(outputEl, val, evaluate(val));
    editor.focus();
  });

  const clearBtn = document.getElementById('repl-clear');
  if (clearBtn) clearBtn.addEventListener('click', () => { outputEl.replaceChildren(); editor.focus(); });

  loadEngine()
    .then((e) => {
      engine = e;
      if (badgeEl) {
        badgeEl.textContent = '⚡ 引擎就绪 · 真实 WASM (Rust + JS Interop)';
        badgeEl.classList.remove('is-loading');
        badgeEl.classList.add('is-live');
      }
      runEl.disabled = false;
      runEl.textContent = '执行 (Enter)';
      // 文档代码块「在 Playground 打开」:?code= 预填并立即执行(签名闭环)。
      let shared = null;
      try { shared = new URLSearchParams(location.search).get('code'); } catch (err) {}
      if (shared && shared.trim()) {
        editor.setValue(shared);
        outputEl.replaceChildren();
        appendLine(outputEl, shared, evaluate(shared));
        return;
      }
      runPreset('basics', outputEl, editor);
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
