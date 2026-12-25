#!/usr/bin/env node
// Zio 统一测试运行器与整合报告（M0）。
//
//   node tools/verify.mjs --profile <check|ci|ci-heavy|wasm|release|selfhost>
//   just verify <profile>        # 等价入口
//
// 每次运行产出单份整合报告：target/reports/latest.md（人读）与
// latest.json（机器读），各门完整输出落 target/reports/logs/<gate>.log。
// 报告含：环境元信息、各 Gate 耗时与通过/失败/跳过数、产物 SHA-256、
// 失败精简诊断与日志路径。退出码 0 = 无失败门（跳过允许，但如实上报）。

import { spawn } from 'node:child_process';
import { appendFileSync, closeSync, existsSync, mkdirSync, openSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { createHash } from 'node:crypto';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { execFileSync } from 'node:child_process';

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const REPORT_DIR = join(ROOT, 'target', 'reports');
const LOG_DIR = join(REPORT_DIR, 'logs');

// ── 参数 ─────────────────────────────────────────────────────────────

function parseArgs(argv) {
  let profile = null;
  let failFast = process.env.CI === 'true';
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === '--profile') profile = argv[++i];
    else if (a.startsWith('--profile=')) profile = a.slice('--profile='.length);
    else if (a === '--fail-fast') failFast = true;
    else if (a === '--no-fail-fast') failFast = false;
    else if (a === '-h' || a === '--help') {
      console.log('usage: node tools/verify.mjs --profile <check|ci|ci-heavy|wasm|release|selfhost> [--fail-fast|--no-fail-fast]');
      process.exit(0);
    } else {
      console.error(`未知参数：${a}`);
      process.exit(2);
    }
  }
  if (!profile || !PROFILES[profile]) {
    console.error(`--profile 必须是 ${Object.keys(PROFILES).join('|')} 之一`);
    process.exit(2);
  }
  return { profile, failFast };
}

// ── 门定义 ───────────────────────────────────────────────────────────
// 每一门就是一条 just recipe（单一来源在 justfile）；prereq 缺失时 SKIP。

function has(cmd) {
  try {
    execFileSync('bash', ['-c', `command -v ${cmd} >/dev/null`], { stdio: 'ignore' });
    return true;
  } catch {
    return false;
  }
}

const needsPython = (gate) => () => (has('python3') ? null : `${gate} 需要 python3`);
const needsPythonModule = (module, gate) => () => {
  if (!has('python3')) return `${gate} 需要 python3`;
  try {
    execFileSync('python3', ['-c', `import ${module}`], { stdio: 'ignore', cwd: ROOT });
    return null;
  } catch {
    return `${gate} 需要 python3 模块 ${module}（缺失时按环境跳过，不作完整验证）`;
  }
};
const needsWasm = () => {
  if (!has('wasm-bindgen')) return 'wasm 门需要 wasm-bindgen-cli（cargo install wasm-bindgen-cli --version 0.2.126 --locked）';
  return null;
};

const GATES = {
  'fmt-check': { recipe: ['fmt-check'], title: '格式化检查' },
  version: { recipe: ['version-check'], title: '版本同步检查' },
  lint: { recipe: ['lint'], title: 'Clippy lint' },
  build: { recipe: ['build'], title: '全目标构建' },
  unit: { recipe: ['test-unit'], title: '核心单测（--lib）' },
  contract: { recipe: ['test-contract'], title: '全量 workspace 合同' },
  wasm: { recipe: ['test-wasm'], title: 'WASM 引擎 + npm 合同', prereq: needsWasm },
  lsp: { recipe: ['test-lsp'], title: 'LSP 构建 + 协议探针', prereq: needsPython('lsp') },
  mcp: { recipe: ['test-mcp'], title: 'MCP 构建 + stdio 合同探针' },
  'contribs-tensor': { recipe: ['test-tensor'], title: 'tensor CPU 合同', prereq: needsPythonModule('torch', 'tensor') },
  'self-host': { recipe: ['test-self-host-raw'], title: '三阶段自举固定点' },
  'build-cli': { recipe: ['build-cli'], title: 'Release CLI 构建' },
  'release-consistency': { recipe: ['release-consistency'], title: '发布一致性断言' },
};

const PROFILES = {
  // 日常开发默认门禁（目标 < 2 min）
  check: ['fmt-check', 'version', 'lint', 'unit'],
  // CI rust 侧（WASM 在 web job 跑）：全量回归剥离 WASM 与自举
  ci: ['fmt-check', 'version', 'lint', 'build', 'contract', 'lsp', 'mcp', 'contribs-tensor'],
  // CI 重型回归（前置 fast-gate 已拦截 fmt/version/lint/unit，此处直跑合同 + LSP + MCP + contribs）
  'ci-heavy': ['contract', 'lsp', 'mcp', 'contribs-tensor'],
  // CI web 侧
  wasm: ['wasm'],
  // 发布前：ci + WASM + 发布产物与一致性断言
  release: ['fmt-check', 'version', 'lint', 'build', 'contract', 'lsp', 'mcp', 'contribs-tensor', 'wasm', 'build-cli', 'release-consistency'],
  // 自举固定点（独立档位）
  selfhost: ['build-cli', 'self-host'],
};

// ── 运行一门 ─────────────────────────────────────────────────────────

function runGate(name, gate) {
  return new Promise((resolveGate) => {
    const started = Date.now();
    const reason = gate.prereq ? gate.prereq() : null;
    if (reason) {
      resolveGate({ name, title: gate.title, status: 'skip', reason, durationMs: 0, passed: null, failed: null, skipped: null });
      return;
    }
    mkdirSync(LOG_DIR, { recursive: true });
    const logPath = join(LOG_DIR, `${name}.log`);
    const fd = openSync(logPath, 'w');
    const child = spawn('just', gate.recipe, { cwd: ROOT, stdio: ['ignore', fd, fd] });
    const t0 = Date.now();
    const tick = setInterval(() => {
      const s = Math.round((Date.now() - t0) / 1000);
      process.stdout.write(`\r  ▸ ${name} … ${s}s`);
    }, 2000);
    // 上限 3 小时（自举档）；超时按失败处理
    const timeout = setTimeout(() => child.kill('SIGKILL'), 3 * 60 * 60 * 1000);
    child.on('close', (code) => {
      clearTimeout(timeout);
      clearInterval(tick);
      process.stdout.write('\r' + ' '.repeat(40) + '\r');
      closeSyncSafe(fd);
      const out = readFileSync(logPath, 'utf8');
      const counts = parseCounts(out);
      resolveGate({
        name,
        title: gate.title,
        status: code === 0 ? 'pass' : 'fail',
        exitCode: code,
        logPath,
        durationMs: Date.now() - started,
        ...counts,
      });
    });
  });
}

function closeSyncSafe(fd) {
  try { closeSync(fd); } catch { /* already closed */ }
}

// cargo test: "test result: ok. 12 passed; 1 failed; 3 ignored; ..."
// node --test (TAP): "# pass 12" / "# fail 1" / "# skipped 2"
function parseCounts(out) {
  let passed = 0, failed = 0, skipped = 0, saw = false;
  const cargo = /test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored/g;
  let m;
  while ((m = cargo.exec(out))) {
    passed += Number(m[1]); failed += Number(m[2]); skipped += Number(m[3]); saw = true;
  }
  const tapPass = /# pass (\d+)/g, tapFail = /# fail (\d+)/g, tapSkip = /# skipped (\d+)/g;
  while ((m = tapPass.exec(out))) { passed += Number(m[1]); saw = true; }
  while ((m = tapFail.exec(out))) { failed += Number(m[1]); saw = true; }
  while ((m = tapSkip.exec(out))) { skipped += Number(m[1]); saw = true; }
  return saw ? { passed, failed, skipped } : { passed: null, failed: null, skipped: null };
}

// ── 环境元信息与产物 ─────────────────────────────────────────────────

function sh(cmd) {
  try { return execFileSync('bash', ['-c', cmd], { encoding: 'utf8', cwd: ROOT }).trim(); } catch { return null; }
}

function envInfo() {
  const rustc = sh('rustc -vV') || '';
  const host = /^host:\s*(.+)$/m.exec(rustc)?.[1] ?? null;
  return {
    timestamp: new Date().toISOString(),
    git: {
      sha: sh('git rev-parse HEAD'),
      branch: sh('git branch --show-current') || '(detached)',
      dirty: Number(sh('git status --porcelain | wc -l') || 0),
    },
    toolchain: {
      rustc: sh('rustc --version'),
      cargo: sh('cargo --version'),
      node: sh('node --version'),
      python: sh('python3 --version'),
    },
    host: host,
    kernel: sh('uname -sr'),
    cpu: sh("grep -m1 'model name' /proc/cpuinfo | cut -d: -f2 | sed 's/^ //'") || sh('uname -m'),
  };
}

function sha256(path) {
  const h = createHash('sha256');
  h.update(readFileSync(path));
  return h.digest('hex');
}

const ARTIFACTS = [
  'target/debug/zio',
  'target/release/zio',
  'target/lsp-selftest/bin/zio-lsp',
  'target/mcp-selftest/bin/zio-mcp',
  'apps/site/public/wasm/zio.wasm',
  'apps/site/public/wasm/zio.js',
  'contribs/node/zio/build-info.json',
];

function artifactsInfo() {
  return ARTIFACTS.filter((p) => existsSync(join(ROOT, p)) && statSync(join(ROOT, p)).isFile())
    .map((p) => {
      const full = join(ROOT, p);
      return { path: p, bytes: statSync(full).size, sha256: sha256(full) };
    });
}

// ── 报告渲染 ─────────────────────────────────────────────────────────

const fmtDur = (ms) => (ms >= 60000 ? `${(ms / 60000).toFixed(1)}m` : `${(ms / 1000).toFixed(1)}s`);
const STATUS_MARK = { pass: 'PASS', fail: 'FAIL', skip: 'SKIP' };

function renderMarkdown(profile, env, gates, totals, artifacts) {
  const lines = [];
  lines.push(`# Zio 测试整合报告 — profile \`${profile}\``);
  lines.push('');
  lines.push(`| 项 | 值 |`);
  lines.push(`| --- | --- |`);
  lines.push(`| 运行时间 | ${env.timestamp} |`);
  lines.push(`| 总耗时 | ${fmtDur(totals.durationMs)} |`);
  lines.push(`| git | ${env.git.sha?.slice(0, 12) ?? '?'} @ ${env.git.branch}${env.git.dirty ? `（${env.git.dirty} 处未提交改动）` : '（干净）'} |`);
  lines.push(`| rustc / cargo | ${env.toolchain.rustc} / ${env.toolchain.cargo} |`);
  lines.push(`| node / python | ${env.toolchain.node} / ${env.toolchain.python} |`);
  lines.push(`| 主机 | ${env.kernel} · ${env.cpu} · target ${env.host} |`);
  lines.push('');
  lines.push('## Gate 总览');
  lines.push('');
  lines.push('| Gate | 结果 | 耗时 | 通过 | 失败 | 跳过 | 日志 |');
  lines.push('| --- | --- | --- | --- | --- | --- | --- |');
  for (const g of gates) {
    const counts = g.passed === null ? '—' : `${g.passed} / ${g.failed} / ${g.skipped}`;
    const log = g.logPath ? g.logPath.replace(REPORT_DIR, 'target/reports') : '—';
    lines.push(`| ${g.name}（${g.title}） | ${STATUS_MARK[g.status]}${g.reason ? `（${g.reason}）` : ''} | ${fmtDur(g.durationMs)} | ${counts.split(' / ')[0]} | ${counts.split(' / ')[1] ?? '—'} | ${counts.split(' / ')[2] ?? '—'} | ${log} |`);
  }
  lines.push('');
  lines.push(`**合计**：通过 ${totals.passed ?? '—'} · 失败 ${totals.failed ?? '—'} · 跳过 ${totals.skipped ?? '—'} · Gate ${totals.pass} pass / ${totals.fail} fail / ${totals.skip} skip`);
  lines.push('');
  const failures = gates.filter((g) => g.status === 'fail');
  if (failures.length) {
    lines.push('## 失败诊断（精简）');
    for (const g of failures) {
      lines.push('');
      lines.push(`### ${g.name}（exit ${g.exitCode}）`);
      lines.push('');
      lines.push(`完整日志：${g.logPath}`);
      lines.push('');
      lines.push('```');
      const tail = readFileSync(g.logPath, 'utf8').split('\n').filter(Boolean).slice(-40).join('\n');
      lines.push(tail);
      lines.push('```');
    }
    lines.push('');
  }
  if (artifacts.length) {
    lines.push('## 产物');
    lines.push('');
    lines.push('| 产物 | 大小 | SHA-256 |');
    lines.push('| --- | --- | --- |');
    for (const a of artifacts) lines.push(`| ${a.path} | ${(a.bytes / 1024).toFixed(1)} KiB | ${a.sha256.slice(0, 16)}… |`);
    lines.push('');
  }
  lines.push(`结论：${failures.length === 0 ? '✅ 全部通过' : `❌ ${failures.length} 个 Gate 失败`}。`);
  return lines.join('\n') + '\n';
}

// ── 主流程 ───────────────────────────────────────────────────────────

async function main() {
  const { profile, failFast } = parseArgs(process.argv.slice(2));
  mkdirSync(LOG_DIR, { recursive: true });
  const env = envInfo();
  const gateNames = PROFILES[profile];
  console.log(`Zio verify — profile ${profile} @ ${env.git.sha?.slice(0, 12)} (${env.git.branch})${failFast ? ' [fail-fast]' : ''}`);
  console.log(`门：${gateNames.join(' → ')}\n`);

  const t0 = Date.now();
  const gates = [];
  for (const name of gateNames) {
    const gate = GATES[name];
    if (!gate) {
      console.error(`未知门：${name}`);
      process.exit(2);
    }
    process.stdout.write(`▶ ${name}（${gate.title}）`);
    const result = await runGate(name, gate);
    gates.push(result);
    const mark = result.status === 'pass' ? '✅ PASS' : result.status === 'skip' ? '⏭️  SKIP' : '❌ FAIL';
    const counts = result.passed === null ? '' : `（${result.passed} 通过 / ${result.failed} 失败 / ${result.skipped} 跳过）`;
    console.log(`${mark} ${fmtDur(result.durationMs)} ${counts}${result.reason ? ` — ${result.reason}` : ''}`);
    if (result.status === 'fail' && result.logPath) {
      const tail = readFileSync(result.logPath, 'utf8').split('\n').filter(Boolean).slice(-80).join('\n');
      console.error(`\n── 失败日志尾部（${name}, exit ${result.exitCode}）──\n${tail}\n────────────────────────────────────────────\n`);
      if (failFast) {
        console.error(`fail-fast 已启用：${name} 失败，中止后续门禁。`);
        break;
      }
    }
  }
  const totals = {
    durationMs: Date.now() - t0,
    pass: gates.filter((g) => g.status === 'pass').length,
    fail: gates.filter((g) => g.status === 'fail').length,
    skip: gates.filter((g) => g.status === 'skip').length,
    passed: gates.reduce((a, g) => a + (g.passed ?? 0), 0),
    failed: gates.reduce((a, g) => a + (g.failed ?? 0), 0),
    skipped: gates.reduce((a, g) => a + (g.skipped ?? 0), 0),
  };
  const artifacts = artifactsInfo();
  const json = {
    profile,
    run: env,
    totals,
    gates: gates.map(({ name, title, status, reason, exitCode, durationMs, passed, failed, skipped, logPath }) => ({
      name, title, status, reason: reason ?? null, exitCode: exitCode ?? null,
      durationMs, passed, failed, skipped,
      log: logPath ? logPath.replace(ROOT + '/', '') : null,
    })),
    artifacts,
  };
  const md = renderMarkdown(profile, env, gates, totals, artifacts);
  writeFileSync(join(REPORT_DIR, 'latest.json'), JSON.stringify(json, null, 2) + '\n');
  writeFileSync(join(REPORT_DIR, 'latest.md'), md);
  if (process.env.GITHUB_STEP_SUMMARY) {
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, md);
  }
  console.log(`\n报告：${join(REPORT_DIR, 'latest.md')} + latest.json`);
  console.log(`汇总：${totals.pass} pass / ${totals.fail} fail / ${totals.skip} skip · 总耗时 ${fmtDur(totals.durationMs)} · 测试 ${totals.passed} 通过 / ${totals.failed} 失败 / ${totals.skipped} 跳过`);
  process.exit(totals.fail > 0 ? 1 : 0);
}

main().catch((err) => {
  console.error(err);
  process.exit(2);
});
