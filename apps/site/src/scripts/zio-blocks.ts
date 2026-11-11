// Interactive zio code blocks: every pre[data-zio-block] in the page becomes
// editable and runnable, with output shown directly beneath it. All blocks
// share ONE engine session (zio-session.ts), so a definition made in one
// block is usable in the next — the same semantics as an org :session.

import { run } from './zio-session';

const RUN_LABEL = '运行';

interface Block {
  pre: HTMLElement;
  code: HTMLElement;
  textarea: HTMLTextAreaElement | null;
  output: HTMLElement;
  status: HTMLElement;
  runBtn: HTMLButtonElement;
  editBtn: HTMLButtonElement;
}

const blocks: Block[] = [];

function codeOf(block: Block): string {
  return block.textarea ? block.textarea.value : (block.code.textContent ?? '');
}

function showOutput(block: Block, text: string, isError: boolean) {
  block.output.textContent = text;
  block.output.toggleAttribute('data-error', isError);
  block.output.hidden = text === '';
}

function setStatus(block: Block, text: string, isError = false) {
  block.status.textContent = text;
  block.status.toggleAttribute('data-error', isError);
}

function setBusy(block: Block, busy: boolean) {
  block.runBtn.disabled = busy;
  block.runBtn.textContent = busy ? '执行中…' : RUN_LABEL;
}

async function execute(block: Block) {
  const source = codeOf(block).trim();
  if (!source) {
    setStatus(block, '代码块为空。', true);
    return;
  }
  if (new TextEncoder().encode(source).length > 65_536) {
    setStatus(block, '源码超过 64 KiB；请缩小示例。', true);
    return;
  }
  setBusy(block, true);
  setStatus(block, '加载引擎并执行…');
  const result = await run(source, 10_000);
  setBusy(block, false);
  const parts: string[] = [];
  if (result.output) parts.push(result.output);
  if (result.truncated) parts.push('[输出已截断]');
  if (result.ok) {
    if (result.value && result.value !== 'nil') parts.push(`=> ${result.value}`);
    else if (!result.output) parts.push('=> nil');
    showOutput(block, parts.join('\n'), false);
    setStatus(block, result.reset ? '完成；注意：共享会话此前已被重置。' : '完成');
  } else {
    parts.push(`Error: ${result.error ?? '未知错误'}`);
    showOutput(block, parts.join('\n'), true);
    setStatus(block, result.reset ? '失败；共享会话已重置。' : '失败；会话定义保留');
    return;
  }
}

function enhance(pre: HTMLElement) {
  if (pre.closest('[data-zio-signature], #doc-execution, .zio-repl-panel')) return;
  if (pre.dataset.zioEnhanced === '1') return; // 幂等:函数地图重渲染会再次扫描
  pre.dataset.zioEnhanced = '1';
  const code = pre.querySelector('code');
  if (!code) return;

  pre.setAttribute('tabindex', '0');
  const toolbar = document.createElement('div');
  toolbar.className = 'zio-block-toolbar';

  const badge = document.createElement('span');
  badge.className = 'zio-block-badge';
  badge.textContent = pre.dataset.language === 'zio' ? 'zio' : (pre.dataset.language ?? '');

  const status = document.createElement('span');
  status.className = 'zio-block-status';

  const runBtn = document.createElement('button');
  runBtn.type = 'button';
  runBtn.className = 'zio-block-btn zio-block-run';
  runBtn.textContent = RUN_LABEL;
  runBtn.title = '在共享会话中执行（Ctrl / ⌘ + Enter）；页面上所有代码块与底部 REPL 共享同一引擎';

  const editBtn = document.createElement('button');
  editBtn.type = 'button';
  editBtn.className = 'zio-block-btn';
  editBtn.textContent = '编辑';
  editBtn.title = '编辑后可直接运行';

  toolbar.append(badge, status, editBtn, runBtn);
  const output = document.createElement('pre');
  output.className = 'zio-block-output';
  output.hidden = true;
  output.setAttribute('aria-live', 'polite');
  pre.after(output);
  pre.before(toolbar);

  const block: Block = { pre, code, textarea: null, output, status, runBtn, editBtn };
  blocks.push(block);

  editBtn.addEventListener('click', () => {
    if (block.textarea) {
      const value = block.textarea.value;
      block.textarea.remove();
      block.textarea = null;
      code.textContent = value;
      pre.hidden = false;
      editBtn.textContent = '编辑';
      return;
    }
    const area = document.createElement('textarea');
    area.className = 'zio-block-editor';
    area.value = code.textContent ?? '';
    area.spellcheck = false;
    area.rows = Math.min(24, Math.max(3, area.value.split('\n').length));
    area.addEventListener('keydown', (event) => {
      if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
        event.preventDefault();
        execute(block);
      }
    });
    pre.hidden = true;
    pre.after(area);
    block.textarea = area;
    editBtn.textContent = '完成';
    area.focus();
  });

  runBtn.addEventListener('click', () => execute(block));
}

export function initZioBlocks() {
  document
    .querySelectorAll<HTMLElement>('pre[data-zio-block]')
    .forEach(enhance);
}

// 函数地图页在客户端重渲染示例块后调用(window 挂载,见 Base.astro)。
if (typeof window !== 'undefined') {
  (window as unknown as { initZioBlocks: () => void }).initZioBlocks = initZioBlocks;
}
