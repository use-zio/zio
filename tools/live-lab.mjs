#!/usr/bin/env node
// Zio Lab：本地交互式四面工作台。
//
//   node tools/live-lab.mjs [--port 4173]
//
// 服务三样东西：
//   - `tools/live-lab.html`：工作台前端（零外部依赖、离线可用）。
//   - `/wasm/*`：`apps/site/public/wasm/` 下的 WASM 引擎，浏览器直接跑第四面。
//   - JSON API：
//       GET  /api/info            仓库版本、git sha、WASM build_info、章节/用例清单
//       GET  /api/case?file=...   单个用例的源码与 manifest 期望
//       POST /api/eval            {source, name} → AST / Meta / VM 三个 Rust 面
//       GET  /api/run-conformance 全部用例 × 三个 Rust 面的结果矩阵
//
// 第四面（Browser WASM）在浏览器里直接跑：浏览器加载 `/wasm/zio_core.js`
// 与 `/wasm/zio_core.wasm`，对同一份源码求值，与服务端三面并排比较。

import { spawnSync } from 'node:child_process';
import { createReadStream, existsSync, readFileSync, statSync } from 'node:fs';
import { createServer } from 'node:http';
import { dirname, extname, join, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(HERE, '..');

// ── 参数 ──────────────────────────────────────────────────────────────

function parseArgs(argv) {
  const options = { port: 4173, host: '127.0.0.1' };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === '--port') {
      index += 1;
      const value = Number(argv[index]);
      if (!Number.isInteger(value) || value < 0 || value > 65535) {
        fail('--port 需要一个 0..65535 的整数端口');
      }
      options.port = value;
    } else if (arg.startsWith('--port=')) {
      const value = Number(arg.slice('--port='.length));
      if (!Number.isInteger(value) || value < 0 || value > 65535) {
        fail('--port 需要一个 0..65535 的整数端口');
      }
      options.port = value;
    } else if (arg === '--host') {
      index += 1;
      options.host = argv[index] ?? '127.0.0.1';
    } else if (arg === '--help' || arg === '-h') {
      console.log('usage: node tools/live-lab.mjs [--port 4173] [--host 127.0.0.1]');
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

// ── 仓库事实 ──────────────────────────────────────────────────────────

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
    // 版本读不到不是致命错误。
  }
  return 'unknown';
}

function wasmBuildInfo() {
  const manifest = join(ROOT, 'apps', 'site', 'public', 'wasm', 'zio_core.js');
  if (!existsSync(manifest)) return null;
  const result = spawnSync('node', ['-e', wasmProbeScript], { cwd: ROOT, encoding: 'utf8' });
  if (result.status !== 0) return null;
  try {
    return JSON.parse(result.stdout.trim());
  } catch {
    return null;
  }
}

const wasmProbeScript = `
import('node:fs').then(async (fs) => {
  const mod = await import('./apps/site/public/wasm/zio_core.js');
  mod.initSync({ module: fs.readFileSync('./apps/site/public/wasm/zio_core.wasm') });
  process.stdout.write(mod.build_info());
});
`;

/** 读 manifest.tsv，得到章节与用例清单。 */
function readManifest() {
  const manifestPath = join(ROOT, 'tests', 'conformance', 'manifest.tsv');
  const text = readFileSync(manifestPath, 'utf8');
  const cases = [];
  for (const line of text.split('\n')) {
    if (!line || line.startsWith('#')) continue;
    const fields = line.split('|');
    if (fields.length !== 3) continue;
    const file = fields[0];
    const chapter = file.split('/')[0] ?? 'misc';
    cases.push({
      file,
      chapter,
      kind: fields[1],
      expected: fields[2],
      source: readFileSync(join(ROOT, 'tests', 'conformance', file), 'utf8'),
    });
  }
  const chapters = [];
  const seen = new Map();
  for (const item of cases) {
    if (!seen.has(item.chapter)) {
      seen.set(item.chapter, []);
      chapters.push(item.chapter);
    }
    seen.get(item.chapter).push(item);
  }
  return { cases, chapters: chapters.map((name) => ({ name, cases: seen.get(name) })) };
}

// ── face_probe ────────────────────────────────────────────────────────

let probePath = null;

function ensureProbe() {
  if (probePath && existsSync(probePath)) return probePath;
  const release = join(ROOT, 'target', 'release', 'examples', 'face_probe');
  const debug = join(ROOT, 'target', 'debug', 'examples', 'face_probe');
  if (!existsSync(release) && !existsSync(debug)) {
    console.error('构建 face_probe（release）…');
    const build = spawnSync(
      'cargo',
      ['build', '-p', 'zio-core', '--example', 'face_probe', '--release'],
      { cwd: ROOT, stdio: 'inherit' }
    );
    if (build.status !== 0) throw new Error('face_probe 构建失败');
  }
  probePath = existsSync(release) ? release : debug;
  return probePath;
}

function runProbe(args, input) {
  const binary = ensureProbe();
  const result = spawnSync(binary, args, {
    cwd: ROOT,
    encoding: 'utf8',
    input: input ?? '',
    maxBuffer: 256 * 1024 * 1024,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error((result.stderr || result.stdout || 'face_probe 失败').trim());
  }
  return result.stdout;
}

/** 三个 Rust 面跑一段任意源码。 */
function evalThreeFaces(source, name) {
  const payload = JSON.stringify({ name: name || 'scratch.zio', source });
  const stdout = runProbe(['--eval'], payload);
  const report = JSON.parse(stdout);
  return report.faces;
}

// ── HTTP ──────────────────────────────────────────────────────────────

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.wasm': 'application/wasm',
  '.json': 'application/json; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.map': 'application/json; charset=utf-8',
};

function sendJson(response, status, body) {
  const payload = JSON.stringify(body);
  response.writeHead(status, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': Buffer.byteLength(payload),
    'cache-control': 'no-store',
  });
  response.end(payload);
}

function sendFile(response, path) {
  const type = MIME[extname(path)] ?? 'application/octet-stream';
  response.writeHead(200, {
    'content-type': type,
    'content-length': statSync(path).size,
    'cache-control': 'no-store',
  });
  createReadStream(path).pipe(response);
}

function readBody(request) {
  return new Promise((resolvePromise, rejectPromise) => {
    const chunks = [];
    request.on('data', (chunk) => chunks.push(chunk));
    request.on('end', () => resolvePromise(Buffer.concat(chunks).toString('utf8')));
    request.on('error', rejectPromise);
  });
}

const options = parseArgs(process.argv.slice(2));
const manifest = readManifest();
const byFile = new Map(manifest.cases.map((item) => [item.file, item]));
const cachedWasmInfo = wasmBuildInfo();

const server = createServer(async (request, response) => {
  const url = new URL(request.url ?? '/', `http://${request.headers.host ?? 'localhost'}`);
  const path = url.pathname;

  try {
    if (path === '/api/info') {
      sendJson(response, 200, {
        version: repoVersion(),
        gitSha: gitSha(),
        wasm: cachedWasmInfo,
        chapters: manifest.chapters.map((chapter) => ({
          name: chapter.name,
          cases: chapter.cases.map((item) => ({
            file: item.file,
            kind: item.kind,
            expected: item.expected,
          })),
        })),
      });
      return;
    }

    if (path === '/api/case') {
      const file = url.searchParams.get('file');
      const item = file ? byFile.get(file) : null;
      if (!item) {
        sendJson(response, 404, { error: `未知用例：${file ?? ''}` });
        return;
      }
      sendJson(response, 200, {
        file: item.file,
        chapter: item.chapter,
        kind: item.kind,
        expected: item.expected,
        source: item.source,
      });
      return;
    }

    if (path === '/api/eval') {
      if (request.method !== 'POST') {
        sendJson(response, 405, { error: 'POST only' });
        return;
      }
      const body = JSON.parse((await readBody(request)) || '{}');
      const source = typeof body.source === 'string' ? body.source : '';
      const name = typeof body.name === 'string' ? body.name : 'scratch.zio';
      sendJson(response, 200, { faces: evalThreeFaces(source, name) });
      return;
    }

    if (path === '/api/run-conformance') {
      const report = JSON.parse(runProbe(['--conformance', '.']));
      sendJson(response, 200, report);
      return;
    }

    if (path.startsWith('/wasm/')) {
      const wasmDir = resolve(ROOT, 'apps', 'site', 'public', 'wasm');
      const name = path.slice('/wasm/'.length);
      const target = resolve(wasmDir, name);
      if (
        !target.startsWith(wasmDir + sep) ||
        !existsSync(target) ||
        !statSync(target).isFile()
      ) {
        sendJson(response, 404, { error: 'not found' });
        return;
      }
      sendFile(response, target);
      return;
    }

    if (path === '/' || path === '/index.html') {
      const page = join(ROOT, 'tools', 'live-lab.html');
      if (!existsSync(page)) {
        sendJson(response, 404, { error: 'tools/live-lab.html 不存在' });
        return;
      }
      sendFile(response, page);
      return;
    }

    sendJson(response, 404, { error: `未知路径：${path}` });
  } catch (error) {
    sendJson(response, 500, { error: error instanceof Error ? error.message : String(error) });
  }
});

server.listen(options.port, options.host, () => {
  const address = server.address();
  const port = typeof address === 'object' && address ? address.port : options.port;
  console.log(`Zio Lab 已启动：http://${options.host}:${port}`);
  console.log(`  WASM 引擎：/wasm/zio_core.js  ·  API：/api/info /api/case /api/eval /api/run-conformance`);
});

for (const signal of ['SIGINT', 'SIGTERM']) {
  process.on(signal, () => {
    server.close(() => process.exit(0));
  });
}
