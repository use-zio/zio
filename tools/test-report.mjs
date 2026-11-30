#!/usr/bin/env node
// Zio 四面一致性报告：AST Bootstrap | Meta Interpreter | Bytecode VM | Browser WASM
//
// 一次运行产出两样东西：终端里的 ANSI 仪表盘，和一个自包含的单文件 HTML 报告。
//
//   node tools/test-report.mjs [--html target/test-report.html] [--chapter 04]
//                              [--release] [--open]
//
// 四个面：
//   - AST Bootstrap / Meta Interpreter / Bytecode VM：`face_probe`（Rust）在
//     三个执行面上各跑一遍，比对口径与
//     `langs/core/tests/conformance_three_face_contract.rs` 完全一致。
//   - Browser WASM：随仓库发布的 WASM 引擎（`apps/site/public/wasm/`），
//     用 `initSync` + `ZioSession` 逐例跑，用同一份 manifest 口径判定。
//
// 退出码：0 = 三个 Rust 面没有未登记的分歧（台账平衡）；1 = 有未登记分歧或
// 台账条目已闭合。WASM 面是浏览器沙箱（无文件系统、无 `require` 目录），
// 它的差异只报告、不判失败。

import { spawnSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, '..');

// ── 参数 ──────────────────────────────────────────────────────────────

function parseArgs(argv) {
  const options = {
    html: join(ROOT, 'target', 'test-report.html'),
    chapter: null,
    release: true,
    open: false,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === '--html') {
      index += 1;
      if (!argv[index]) fail('--html 需要一个路径参数');
      options.html = resolve(ROOT, argv[index]);
    } else if (arg.startsWith('--html=')) {
      options.html = resolve(ROOT, arg.slice('--html='.length));
    } else if (arg === '--chapter') {
      index += 1;
      if (!argv[index]) fail('--chapter 需要一个章节前缀参数');
      options.chapter = argv[index];
    } else if (arg.startsWith('--chapter=')) {
      options.chapter = arg.slice('--chapter='.length);
    } else if (arg === '--release') {
      options.release = true;
    } else if (arg === '--debug') {
      options.release = false;
    } else if (arg === '--open') {
      options.open = true;
    } else if (arg === '--help' || arg === '-h') {
      console.log(
        'usage: node tools/test-report.mjs [--html target/test-report.html] [--chapter 04] [--release] [--open]'
      );
      process.exit(0);
    } else {
      fail(`未知参数：${arg}`);
    }
  }
  return options;
}

function fail(message) {
  console.error(message);
  process.exit(2);
}

// ── 颜色 ──────────────────────────────────────────────────────────────

const useColor =
  process.env.NO_COLOR === undefined && process.env.TERM !== 'dumb' && process.stdout.isTTY;

const paint = (code) => (text) => (useColor ? `[${code}m${text}[0m` : String(text));
const bold = paint('1');
const dim = paint('2');
const red = paint('31');
const green = paint('32');
const yellow = paint('33');
const blue = paint('34');
const magenta = paint('35');
const cyan = paint('36');
const grey = paint('90');

// ── 小工具 ────────────────────────────────────────────────────────────

function run(command, args, options = {}) {
  const result = spawnSync(command, args, {
    cwd: ROOT,
    encoding: 'utf8',
    maxBuffer: 256 * 1024 * 1024,
    ...options,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    const detail = (result.stderr || result.stdout || '').trim();
    throw new Error(`${command} ${args.join(' ')} 退出码 ${result.status}${detail ? `：\n${detail}` : ''}`);
  }
  return result;
}

function gitSha() {
  const result = spawnSync('git', ['rev-parse', '--short', 'HEAD'], {
    cwd: ROOT,
    encoding: 'utf8',
  });
  return result.status === 0 ? result.stdout.trim() : 'unknown';
}

function repoVersion() {
  try {
    const cargo = readFileSync(join(ROOT, 'Cargo.toml'), 'utf8');
    const match = cargo.match(/^\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"/m);
    if (match) return match[1];
  } catch {
    // 版本读不到不是致命错误：报告照常产出，只是版本未知。
  }
  return 'unknown';
}

// ── WASM 面 ───────────────────────────────────────────────────────────

/**
 * 载入随仓库发布的 WASM 引擎。返回 { buildInfo, runCase }。
 * `runCase(source)` 用一个全新的 session 跑一段程序（session 之间不共享
 * 定义），返回 { ok, value, stdout, error }。
 */
async function loadWasmEngine() {
  const wasmDir = join(ROOT, 'apps', 'site', 'public', 'wasm');
  const jsPath = join(wasmDir, 'zio_core.js');
  const wasmPath = join(wasmDir, 'zio_core.wasm');
  const module = await import(pathToFileURL(jsPath).href);
  const bytes = readFileSync(wasmPath);
  module.initSync({ module: bytes });
  const buildInfo = JSON.parse(module.build_info());

  // WASM 的 IO host 会把 print/println 镜像到 console，Node 下会污染本工具
  // 的 stdout：评估期间把 console 静音，输出由 `eval_capture` 的 `output`
  // 字段给出。
  const original = { log: console.log, error: console.error, warn: console.warn };
  const silenced = () => {};

  const runCase = async (source) => {
    console.log = silenced;
    console.error = silenced;
    console.warn = silenced;
    try {
      const session = new module.ZioSession();
      try {
        const capture = session.eval_capture(source);
        return {
          ok: !capture.error,
          value: capture.value,
          stdout: capture.output,
          error: capture.error ? capture.value : null,
        };
      } finally {
        if (typeof session.free === 'function') session.free();
      }
    } finally {
      console.log = original.log;
      console.error = original.error;
      console.warn = original.warn;
    }
  };

  return { buildInfo, runCase };
}

/**
 * WASM 面的 stdout 拼接口径：捕获到的输出，加上非 nil 的主值那一行
 * （CLI 面按 ADR-050 §7 打印退出显示）。WASM 侧没有多值退出显示，
 * 多值用例上的差异会在报告里显式标出。
 */
function wasmStdout(capture) {
  let stdout = capture.stdout ?? '';
  if (capture.ok && capture.value !== 'nil') {
    stdout += `${capture.value}\n`;
  }
  return stdout;
}

/** 用 manifest 口径判定一个观察：kind=output 比 stdout，kind=error 比错误文本。 */
function judgeExpectation(kind, expected, observed) {
  if (kind === 'output') {
    if (!observed.ok) {
      return { pass: false, detail: `应当成功却报错：${observed.error ?? ''}` };
    }
    const stdout = observed.stdout.trimEnd();
    if (stdout === expected) return { pass: true, detail: null };
    return {
      pass: false,
      detail: `stdout 不匹配：期望 ${JSON.stringify(expected)}，实际 ${JSON.stringify(stdout)}`,
    };
  }
  if (kind === 'error') {
    if (observed.ok) {
      return { pass: false, detail: `应当报错却成功，值为 ${observed.value}` };
    }
    const text = observed.error ?? '';
    if (text.includes(expected)) return { pass: true, detail: null };
    return { pass: false, detail: `错误文本缺少 ${JSON.stringify(expected)}：${text}` };
  }
  return { pass: false, detail: `未知用例种类：${kind}` };
}

// ── 主流程 ────────────────────────────────────────────────────────────

const options = parseArgs(process.argv.slice(2));
const startedAt = Date.now();

console.log(bold(cyan('Zio 四面一致性报告')) + dim('  AST Bootstrap | Meta Interpreter | Bytecode VM | Browser WASM'));
console.log(dim(`仓库 ${ROOT}`));

// 1) 构建探针。
const profile = options.release ? 'release' : 'debug';
console.log(dim(`构建 face_probe（${profile}）…`));
run('cargo', ['build', '-p', 'zio-core', '--example', 'face_probe', ...(options.release ? ['--release'] : [])]);
const probe = join(ROOT, 'target', profile, 'examples', 'face_probe');

// 2) 三个 Rust 面。
console.log(dim('运行 Rust 三面…'));
const probeRun = run(probe, ['--conformance', '.']);
const probeReport = JSON.parse(probeRun.stdout);
let cases = probeReport.cases;
if (options.chapter) {
  const prefix = options.chapter.endsWith('-') ? options.chapter : `${options.chapter}-`;
  cases = cases.filter((item) => item.chapter === options.chapter || item.chapter.startsWith(prefix));
  if (cases.length === 0) fail(`没有章节匹配 ${options.chapter}`);
  console.log(dim(`只跑章节 ${options.chapter}（${cases.length} 例）`));
}

// 3) WASM 面。
const wasm = await loadWasmEngine();
console.log(dim('运行 Browser WASM 面…'));
for (const item of cases) {
  const wasmStarted = Date.now();
  const capture = await wasm.runCase(item.source);
  const elapsed = Date.now() - wasmStarted;
  const composed = wasmStdout(capture);
  // 判定用的是拼好的 stdout（捕获输出 + 非 nil 主值那一行），与 Rust 面的
  // 比对口径同形：报告里 `stdout` 存原始捕获，`observed` 存参与比对的那份。
  const judged = judgeExpectation(item.kind, item.expected, {
    ok: capture.ok,
    value: capture.ok ? capture.value : '',
    stdout: composed,
    error: capture.error,
  });
  item.faces.wasm = {
    ok: capture.ok,
    value: capture.ok ? capture.value : '',
    stdout: capture.stdout,
    error: capture.error,
    elapsed_ms: elapsed,
    status: judged.pass ? 'pass' : 'fail',
    observed: composed,
    detail: judged.detail,
  };
}

// 4) 汇总：每个用例的跨面状态。
const FACE_KEYS = ['bootstrap', 'meta', 'vm', 'wasm'];
const FACE_LABELS = {
  bootstrap: 'AST Bootstrap',
  meta: 'Meta Interpreter',
  vm: 'Bytecode VM',
  wasm: 'Browser WASM',
};

for (const item of cases) {
  const statuses = FACE_KEYS.map((key) => item.faces[key]?.status ?? 'fail');
  const rustStatuses = statuses.slice(0, 3);
  const unregistered = rustStatuses.filter((status) => status === 'fail').length;
  const gaps = rustStatuses.filter((status) => status === 'gap').length;
  const wasmFailed = statuses[3] === 'fail';
  item.wasm_status = statuses[3];
  if (unregistered > 0) item.status = 'fail';
  else if (gaps > 0) item.status = 'gap';
  else if (wasmFailed) item.status = 'wasm-diff';
  else item.status = 'pass';
  item.unregistered = unregistered;
  item.gaps = gaps;
}

// ── 终端仪表盘 ────────────────────────────────────────────────────────

const sha = gitSha();
const version = repoVersion();
const wasmInfo = wasm.buildInfo;
const totalMs = Date.now() - startedAt;

const counts = { pass: 0, gap: 0, fail: 0, 'wasm-diff': 0 };
for (const item of cases) counts[item.status] += 1;

const chapters = [...new Set(cases.map((item) => item.chapter))].sort();
const chapterStats = new Map();
for (const chapter of chapters) {
  const rows = cases.filter((item) => item.chapter === chapter);
  const stat = { chapter, total: rows.length, pass: 0, gap: 0, fail: 0, 'wasm-diff': 0 };
  for (const row of rows) stat[row.status] += 1;
  chapterStats.set(chapter, stat);
}

const banner = `${bold('ZIO')} v${version} ${dim('·')} ${dim(sha)} ${dim('·')} wasm ${wasmInfo.version ?? '?'} ${dim(
  `(${wasmInfo.commit?.slice(0, 7) ?? '?'} ${wasmInfo.profile ?? '?'})`
)} ${dim('·')} ${totalMs} ms`;
console.log('');
console.log(bold('═'.repeat(96)));
console.log(`  ${banner}`);
console.log(bold('═'.repeat(96)));
console.log('');

const summaryLine = [
  `${green('PASS')} ${bold(String(counts.pass))}`,
  `${yellow('GAP')} ${bold(String(counts.gap))}`,
  `${red('FAIL')} ${bold(String(counts.fail))}`,
  `${magenta('WASM DIFF')} ${bold(String(counts['wasm-diff']))}`,
  dim(`共 ${cases.length} 例`),
].join(dim(' · '));
console.log(`  ${summaryLine}`);
console.log('');

// 章节表。
const chapterHeader = [
  '章节'.padEnd(18),
  '用例'.padStart(5),
  'AST'.padStart(7),
  'META'.padStart(7),
  'VM'.padStart(7),
  'WASM'.padStart(7),
  '耗时'.padStart(10),
].join(' ');
console.log('  ' + bold(chapterHeader));
console.log('  ' + dim('─'.repeat(78)));

function faceMark(status) {
  if (status === 'pass') return green('✓');
  if (status === 'gap') return yellow('▲');
  if (status === 'fail') return red('✗');
  return magenta('≠');
}

for (const chapter of chapters) {
  const stat = chapterStats.get(chapter);
  const rows = cases.filter((item) => item.chapter === chapter);
  const elapsed = rows.reduce((sum, row) => sum + faceElapsed(row), 0);
  const cells = FACE_KEYS.map((key) => {
    const failed = rows.filter((row) => row.faces[key]?.status === 'fail').length;
    const gap = rows.filter((row) => row.faces[key]?.status === 'gap').length;
    if (failed > 0) return red(`${failed}✗`.padStart(7));
    if (gap > 0) return yellow(`${gap}▲`.padStart(7));
    return green('✓'.padStart(7));
  });
  console.log(
    '  ' +
      [
        cyan(stat.chapter).padEnd(18 + (useColor ? 9 : 0)),
        String(stat.total).padStart(5),
        ...cells,
        `${Math.round(elapsed)}ms`.padStart(10),
      ].join(' ')
  );
}
console.log('');

// 最慢的用例。
const slowest = [...cases]
  .map((item) => ({ item, elapsed: faceElapsed(item) }))
  .sort((left, right) => right.elapsed - left.elapsed)
  .slice(0, 10);
console.log('  ' + bold('最慢的 10 个用例'));
console.log('  ' + dim('─'.repeat(78)));
for (const { item, elapsed } of slowest) {
  const breakdown = FACE_KEYS.map(
    (key) => `${key} ${(item.faces[key]?.elapsed_ms ?? 0).toFixed(1)}ms`
  ).join(dim(' · '));
  console.log(
    `  ${String(Math.round(elapsed)).padStart(7)}ms  ${item.file.padEnd(42)} ${dim(breakdown)}`
  );
}
console.log('');

// 失败与跨面分歧。
const problems = cases.filter((item) => item.status !== 'pass');
if (problems.length === 0) {
  console.log('  ' + green('✓ 所有用例四面一致，无未登记分歧，台账平衡'));
} else {
  console.log('  ' + bold('失败与跨面分歧'));
  console.log('  ' + dim('─'.repeat(78)));
  for (const item of problems) {
    const label =
      item.status === 'fail'
        ? red('FAIL')
        : item.status === 'gap'
          ? yellow('GAP')
          : magenta('WASM DIFF');
    console.log(`  ${label} ${bold(item.file)} ${dim(`(${item.kind} · 期望 ${JSON.stringify(item.expected)})`)}`);
    for (const key of FACE_KEYS) {
      const face = item.faces[key];
      if (!face) continue;
      if (face.status === 'pass' && item.status !== 'wasm-diff') continue;
      const mark = faceMark(face.status);
      const detail = face.detail ? dim(` — ${face.detail}`) : '';
      const gapReason = face.gap_reason ? dim(` — ${face.gap_reason}`) : '';
      console.log(`      ${mark} ${FACE_LABELS[key].padEnd(18)} ${dim(`status=${face.status}`)}${detail}${gapReason}`);
      if (item.status === 'wasm-diff' && key === 'wasm' && face.detail) {
        console.log(`        ${dim('实际 stdout:')} ${JSON.stringify(face.observed ?? face.stdout ?? '')}`);
      }
    }
    console.log('');
  }
}

// 台账平衡（与合同测试同一纪律）。
const summary = probeReport.summary ?? {};
if ((summary.unregistered_failures?.length ?? 0) > 0) {
  console.log('  ' + red('未登记的分歧（合同测试会红）：'));
  for (const failure of summary.unregistered_failures) {
    console.log(`      ${failure.face.padEnd(10)} ${failure.file} — ${failure.detail}`);
  }
}
if ((summary.stale_gaps?.length ?? 0) > 0) {
  console.log('  ' + yellow('台账条目已闭合（合同测试会红，需要摘除）：'));
  for (const gap of summary.stale_gaps) {
    console.log(`      ${gap.face.padEnd(10)} ${gap.file} — ${gap.reason}`);
  }
}
console.log('');

// ── HTML 报告 ────────────────────────────────────────────────────────

const payload = {
  generated_at: new Date().toISOString(),
  repo: { root: ROOT, version, sha },
  wasm: wasmInfo,
  total_ms: totalMs,
  rust_probe: { total_ms: probeReport.total_ms, summary: probeReport.summary },
  counts,
  chapters: chapters.map((chapter) => chapterStats.get(chapter)),
  cases: cases.map((item) => ({
    file: item.file,
    chapter: item.chapter,
    kind: item.kind,
    expected: item.expected,
    source: item.source,
    status: item.status,
    faces: Object.fromEntries(
      FACE_KEYS.map((key) => [
        key,
        {
          label: FACE_LABELS[key],
          status: item.faces[key]?.status ?? 'fail',
          ok: item.faces[key]?.ok ?? false,
          value: item.faces[key]?.value ?? '',
          stdout: item.faces[key]?.stdout ?? '',
          error: item.faces[key]?.error ?? null,
          observed: item.faces[key]?.observed ?? '',
          detail: item.faces[key]?.detail ?? null,
          gap_reason: item.faces[key]?.gap_reason ?? null,
          elapsed_ms: item.faces[key]?.elapsed_ms ?? 0,
        },
      ])
    ),
  })),
};

mkdirSync(dirname(options.html), { recursive: true });
writeFileSync(options.html, renderHtml(payload), 'utf8');
console.log(`  ${green('HTML 报告：')} ${options.html}`);

if (options.open) {
  const opener = process.platform === 'darwin' ? 'open' : process.platform === 'win32' ? 'start' : 'xdg-open';
  spawnSync(opener, [options.html], { stdio: 'ignore' });
}

// ── 退出码 ────────────────────────────────────────────────────────────

const unregisteredCount = summary.unregistered_failures?.length ?? 0;
const staleCount = summary.stale_gaps?.length ?? 0;
if (unregisteredCount > 0 || staleCount > 0) {
  console.log('');
  console.log(red(`✗ Rust 三面台账不平衡：${unregisteredCount} 条未登记分歧，${staleCount} 条已闭合条目`));
  process.exit(1);
}
console.log('');
console.log(green('✓ Rust 三面台账平衡（未登记分歧 0，已闭合条目 0）'));
process.exit(0);

// ── HTML 渲染 ────────────────────────────────────────────────────────

function faceElapsed(item) {
  return FACE_KEYS.reduce((sum, key) => sum + (item.faces[key]?.elapsed_ms ?? 0), 0);
}

function escapeHtml(text) {
  return String(text ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function renderHtml(data) {
  const json = JSON.stringify(data).replace(/</g, '\\u003c');
  return `<!DOCTYPE html>
<html lang="zh-CN" data-theme="dark">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Zio 四面一致性报告</title>
<style>
  :root {
    --bg: #0e1116;
    --bg-elev: #161b22;
    --bg-elev-2: #1c2330;
    --border: #2a3240;
    --fg: #e6edf3;
    --fg-dim: #8b98a8;
    --accent: #4c9aff;
    --pass: #3fb950;
    --gap: #d29922;
    --fail: #f85149;
    --wasm: #bc8cff;
    --mono: ui-monospace, SFMono-Regular, "SF Mono", Menlo, Consolas, monospace;
  }
  html[data-theme="light"] {
    --bg: #f6f8fa;
    --bg-elev: #ffffff;
    --bg-elev-2: #f0f3f6;
    --border: #d0d7de;
    --fg: #1f2328;
    --fg-dim: #59636e;
    --accent: #0969da;
    --pass: #1a7f37;
    --gap: #9a6700;
    --fail: #cf222e;
    --wasm: #8250df;
  }
  * { box-sizing: border-box; }
  body {
    margin: 0;
    background: var(--bg);
    color: var(--fg);
    font: 14px/1.55 -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "Helvetica Neue", sans-serif;
  }
  header {
    position: sticky; top: 0; z-index: 10;
    display: flex; flex-wrap: wrap; gap: 12px; align-items: center;
    padding: 14px 22px;
    background: var(--bg-elev);
    border-bottom: 1px solid var(--border);
  }
  header h1 { margin: 0; font-size: 16px; letter-spacing: .3px; }
  header h1 span { color: var(--accent); }
  .chip {
    font: 12px/1.4 var(--mono);
    color: var(--fg-dim);
    background: var(--bg-elev-2);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 3px 10px;
  }
  .spacer { flex: 1; }
  button, select, input {
    font: inherit;
    color: var(--fg);
    background: var(--bg-elev-2);
    border: 1px solid var(--border);
    border-radius: 7px;
    padding: 5px 10px;
  }
  button { cursor: pointer; }
  button:hover { border-color: var(--accent); }
  main { padding: 22px; max-width: 1600px; margin: 0 auto; }
  .kpis { display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: 12px; margin-bottom: 20px; }
  .kpi {
    background: var(--bg-elev); border: 1px solid var(--border); border-radius: 11px; padding: 14px 16px;
  }
  .kpi .label { font-size: 11px; text-transform: uppercase; letter-spacing: .09em; color: var(--fg-dim); }
  .kpi .value { font: 700 26px/1.2 var(--mono); margin-top: 4px; }
  .kpi.pass .value { color: var(--pass); }
  .kpi.gap .value { color: var(--gap); }
  .kpi.fail .value { color: var(--fail); }
  .kpi.wasm .value { color: var(--wasm); }
  .toolbar { display: flex; flex-wrap: wrap; gap: 10px; align-items: center; margin-bottom: 14px; }
  .pills { display: flex; flex-wrap: wrap; gap: 6px; }
  .pill {
    padding: 4px 11px; border-radius: 999px; border: 1px solid var(--border);
    background: var(--bg-elev-2); cursor: pointer; font-size: 12.5px;
  }
  .pill[aria-pressed="true"] { background: var(--accent); border-color: var(--accent); color: #fff; }
  .pill .count { color: var(--fg-dim); margin-left: 5px; font-family: var(--mono); font-size: 11px; }
  .pill[aria-pressed="true"] .count { color: rgba(255,255,255,.75); }
  table { width: 100%; border-collapse: collapse; }
  thead th {
    text-align: left; font-size: 11px; text-transform: uppercase; letter-spacing: .08em;
    color: var(--fg-dim); padding: 8px 10px; border-bottom: 1px solid var(--border);
    position: sticky; top: 57px; background: var(--bg);
  }
  tbody tr.file-row { border-bottom: 1px solid var(--border); cursor: pointer; }
  tbody tr.file-row:hover { background: var(--bg-elev); }
  td { padding: 7px 10px; vertical-align: top; }
  td.file { font-family: var(--mono); font-size: 12.5px; word-break: break-all; }
  td.file .chapter { color: var(--fg-dim); }
  td.expected-cell {
    font-family: var(--mono); font-size: 12px; color: var(--fg-dim);
    max-width: 260px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
  }
  .badge {
    display: inline-block; padding: 1px 8px; border-radius: 999px;
    font: 600 11px/1.7 var(--mono); letter-spacing: .04em;
  }
  .badge.pass { color: var(--pass); border: 1px solid var(--pass); }
  .badge.gap { color: var(--gap); border: 1px solid var(--gap); }
  .badge.fail { color: var(--fail); border: 1px solid var(--fail); }
  .badge.wasm-diff { color: var(--wasm); border: 1px solid var(--wasm); }
  .muted { color: var(--fg-dim); font-family: var(--mono); font-size: 12px; }
  tr.detail > td { background: var(--bg-elev); padding: 14px 16px 20px; }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(290px, 1fr)); gap: 12px; }
  .panel { background: var(--bg-elev-2); border: 1px solid var(--border); border-radius: 10px; padding: 11px 13px; }
  .panel h3 { margin: 0 0 8px; font-size: 12.5px; letter-spacing: .04em; display: flex; gap: 8px; align-items: center; }
  .panel pre {
    margin: 6px 0 0; padding: 8px 10px; background: var(--bg); border: 1px solid var(--border);
    border-radius: 7px; font: 12px/1.5 var(--mono); white-space: pre-wrap; word-break: break-word;
    max-height: 260px; overflow: auto;
  }
  .panel .row { font: 12px/1.6 var(--mono); color: var(--fg-dim); }
  .panel .row b { color: var(--fg); font-weight: 600; }
  .source { margin: 0 0 12px; }
  .source pre { margin: 0; padding: 11px 13px; background: var(--bg-elev-2); border: 1px solid var(--border);
    border-radius: 9px; font: 12.5px/1.6 var(--mono); white-space: pre-wrap; overflow: auto; }
  .expected { font: 12px/1.6 var(--mono); color: var(--fg-dim); margin-bottom: 10px; }
  .empty { padding: 40px; text-align: center; color: var(--fg-dim); }
  .legend { display: flex; gap: 14px; flex-wrap: wrap; font-size: 12px; color: var(--fg-dim); margin-bottom: 12px; }
</style>
</head>
<body>
<header>
  <h1><span>ZIO</span> 四面一致性报告</h1>
  <span class="chip">v${escapeHtml(data.repo.version)}</span>
  <span class="chip">${escapeHtml(data.repo.sha)}</span>
  <span class="chip">wasm ${escapeHtml(data.wasm.version ?? '?')} · ${escapeHtml((data.wasm.commit ?? '').slice(0, 7))} · ${escapeHtml(data.wasm.profile ?? '?')}</span>
  <span class="chip">${Math.round(data.total_ms)} ms</span>
  <span class="spacer"></span>
  <input id="search" type="search" placeholder="搜索用例 / 章节 / 期望输出" size="30">
  <select id="status-filter">
    <option value="all">全部状态</option>
    <option value="pass">Pass</option>
    <option value="fail">Fail</option>
    <option value="gap">Face Gap</option>
    <option value="wasm-diff">WASM Diff</option>
  </select>
  <button id="theme-toggle" type="button">切换主题</button>
</header>
<main>
  <div class="kpis">
    <div class="kpi"><div class="label">用例</div><div class="value">${data.cases.length}</div></div>
    <div class="kpi pass"><div class="label">Pass</div><div class="value">${data.counts.pass}</div></div>
    <div class="kpi gap"><div class="label">Face Gap</div><div class="value">${data.counts.gap}</div></div>
    <div class="kpi fail"><div class="label">Fail</div><div class="value">${data.counts.fail}</div></div>
    <div class="kpi wasm"><div class="label">WASM Diff</div><div class="value">${data.counts['wasm-diff']}</div></div>
  </div>

  <div class="toolbar">
    <div class="pills" id="chapter-pills"></div>
  </div>
  <div class="legend">
    <span>AST = AST Bootstrap</span><span>Meta = 元解释器</span><span>VM = 指令虚拟机</span><span>WASM = 浏览器 WASM 引擎</span>
    <span>▲ = 台账登记的跨面缺口</span><span>≠ = WASM 面与 manifest 期望不一致</span>
  </div>
  <table>
    <thead>
      <tr>
        <th style="width:32%">用例</th>
        <th>类型</th>
        <th>期望</th>
        <th>AST</th><th>Meta</th><th>VM</th><th>WASM</th>
        <th style="width:12%">耗时</th>
      </tr>
    </thead>
    <tbody id="rows"></tbody>
  </table>
  <div class="empty" id="empty" hidden>没有匹配的用例。</div>
</main>
<script id="zio-report-data" type="application/json">${json}</script>
<script>
(() => {
  const data = JSON.parse(document.getElementById('zio-report-data').textContent);
  const FACES = ['bootstrap', 'meta', 'vm', 'wasm'];
  const FACE_SHORT = { bootstrap: 'AST', meta: 'Meta', vm: 'VM', wasm: 'WASM' };
  const STATUS_TEXT = { pass: '✓ PASS', gap: '▲ GAP', fail: '✗ FAIL', 'wasm-diff': '≠ DIFF' };
  const STATUS_CLASS = { pass: 'pass', gap: 'gap', fail: 'fail', 'wasm-diff': 'wasm-diff' };

  const rows = document.getElementById('rows');
  const empty = document.getElementById('empty');
  const pills = document.getElementById('chapter-pills');
  const search = document.getElementById('search');
  const statusFilter = document.getElementById('status-filter');

  let chapter = 'all';
  const expanded = new Set();

  const esc = (text) => String(text ?? '')
    .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

  const chapterCounts = new Map();
  for (const item of data.cases) {
    chapterCounts.set(item.chapter, (chapterCounts.get(item.chapter) ?? 0) + 1);
  }

  function renderPills() {
    pills.textContent = '';
    const make = (name, label, count) => {
      const button = document.createElement('button');
      button.className = 'pill';
      button.type = 'button';
      button.setAttribute('aria-pressed', String(chapter === name));
      button.textContent = label;
      const badge = document.createElement('span');
      badge.className = 'count';
      badge.textContent = count;
      button.appendChild(badge);
      button.addEventListener('click', () => { chapter = name; renderPills(); render(); });
      pills.appendChild(button);
    };
    make('all', '全部', data.cases.length);
    for (const [name, count] of [...chapterCounts.entries()].sort()) make(name, name, count);
  }

  function faceBadge(face) {
    if (!face) return '<span class="muted">—</span>';
    const cls = STATUS_CLASS[face.status] ?? 'fail';
    return '<span class="badge ' + cls + '">' + esc(STATUS_TEXT[face.status] ?? face.status) + '</span>';
  }

  function panel(item, key) {
    const face = item.faces[key];
    if (!face) return '';
    const parts = [];
    parts.push('<div class="row">状态：<b>' + esc(STATUS_TEXT[face.status] ?? face.status) + '</b> · ' + (face.elapsed_ms ?? 0).toFixed(1) + ' ms</div>');
    if (face.gap_reason) parts.push('<div class="row">台账理由：' + esc(face.gap_reason) + '</div>');
    if (face.value) parts.push('<div class="row">返回值：<b>' + esc(face.value) + '</b></div>');
    if (face.stdout) parts.push('<div class="row">stdout</div><pre>' + esc(face.stdout) + '</pre>');
    if (face.error) parts.push('<div class="row">error</div><pre>' + esc(face.error) + '</pre>');
    if (face.detail) parts.push('<div class="row">判定：' + esc(face.detail) + '</div>');
    if (face.observed && face.observed !== face.stdout) {
      parts.push('<div class="row">参与比对的 stdout</div><pre>' + esc(face.observed) + '</pre>');
    }
    return '<div class="panel"><h3>' + esc(face.label) + faceBadge(face) + '</h3>' + parts.join('') + '</div>';
  }

  function detailCell(item) {
    const cells = FACES.map((key) => '<div>' + panel(item, key) + '</div>').join('');
    return '<div class="source"><pre>' + esc(item.source) + '</pre></div>'
      + '<div class="expected">期望（' + esc(item.kind) + '）：' + esc(item.expected) + '</div>'
      + '<div class="grid">' + cells + '</div>';
  }

  function render() {
    const needle = search.value.trim().toLowerCase();
    const wanted = statusFilter.value;
    rows.textContent = '';
    let shown = 0;
    for (const item of data.cases) {
      if (chapter !== 'all' && item.chapter !== chapter) continue;
      if (wanted !== 'all' && item.status !== wanted) continue;
      if (needle) {
        const haystack = [item.file, item.chapter, item.expected, item.source].join(' ').toLowerCase();
        if (!haystack.includes(needle)) continue;
      }
      shown += 1;
      const elapsed = FACES.reduce((sum, key) => sum + (item.faces[key]?.elapsed_ms ?? 0), 0);
      const tr = document.createElement('tr');
      tr.className = 'file-row';
      const chapterSpan = item.chapter + '/';
      const hasChapterPrefix = item.file.startsWith(chapterSpan);
      const fileName = hasChapterPrefix ? item.file.slice(chapterSpan.length) : item.file;
      tr.innerHTML =
        '<td class="file">'
        + (hasChapterPrefix ? '<span class="chapter">' + esc(chapterSpan) + '</span>' : '')
        + esc(fileName) + '</td>'
        + '<td><span class="muted">' + esc(item.kind) + '</span></td>'
        + '<td class="expected-cell" title="' + esc(item.expected) + '">' + esc(item.expected) + '</td>'
        + FACES.map((key) => '<td>' + faceBadge(item.faces[key]) + '</td>').join('')
        + '<td class="muted">' + Math.round(elapsed) + ' ms</td>';
      tr.addEventListener('click', () => {
        if (expanded.has(item.file)) expanded.delete(item.file); else expanded.add(item.file);
        render();
      });
      rows.appendChild(tr);
      if (expanded.has(item.file)) {
        // 明细行的 <td> 由 DOM 直接建：把 <tr> 塞进 innerHTML 会被 HTML
        // 解析器提升出去，行就丢了。
        const detail = document.createElement('tr');
        detail.className = 'detail';
        const cell = document.createElement('td');
        cell.colSpan = 8;
        cell.innerHTML = detailCell(item);
        detail.appendChild(cell);
        rows.appendChild(detail);
      }
    }
    empty.hidden = shown > 0;
  }

  search.addEventListener('input', render);
  statusFilter.addEventListener('change', render);
  document.getElementById('theme-toggle').addEventListener('click', () => {
    const root = document.documentElement;
    root.dataset.theme = root.dataset.theme === 'dark' ? 'light' : 'dark';
  });

  renderPills();
  render();
})();
</script>
</body>
</html>
`;
}
