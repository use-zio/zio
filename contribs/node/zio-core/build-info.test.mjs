// npm 包侧构建产物身份的合同校验。
//
// 包内的 build-info.json 是这个包的身份：它回答「这份 wasm 是哪一次构建、
// 从哪个提交、用什么目标平台产出的」。合同有三条：
//
// 1. 形状与站点侧（apps/site/src/lib/build-info.mjs）完全一致，字段名不多不少。
// 2. 拿不到的事实是 null，不是编出来的值。
// 3. files 列表指得到一个真实存在的文件 —— npm 只发布 files 里的东西，列了
//    一个不存在的文件等于没列。
//
// 站点侧与 npm 侧的取值必须一致，所以这里把两边的实现放在一起对账：形状相同
// 还不够，同一份工作树读出来的事实也得相同。
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { collectBuildInfo, repoRoot, UNKNOWN, writeBuildInfo } from './scripts/build-info.mjs';
import { getBuildInfo } from '../../../apps/site/src/lib/build-info.mjs';

const pkgDir = dirname(fileURLToPath(import.meta.url));
const manifest = JSON.parse(readFileSync(join(pkgDir, 'package.json'), 'utf8'));

// 合同字段：站点与 npm 共用。
const CONTRACT_FIELDS = ['name', 'version', 'commit', 'ref', 'build_time', 'target', 'profile', 'dirty'];
const ISO_UTC = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/;
const COMMIT_HASH = /^(?:[a-f\d]{40}|[a-f\d]{64})$/i;

// 环境可能没有 git（打包机不一定带 git）：与工作树事实相关的用例跳过。
const hasGit = (() => {
  try {
    execFileSync('git', ['--version'], { stdio: ['ignore', 'pipe', 'ignore'] });
    return true;
  } catch {
    return false;
  }
})();
const withoutGit = hasGit ? false : '环境没有 git，跳过';

// 独立解析 Cargo.toml 的 workspace version：校验脚本不复用被校验的那段解析
// 逻辑，否则两边一起错时校验会一起通过。
function workspaceVersion(root) {
  const cargo = readFileSync(join(root, 'Cargo.toml'), 'utf8');
  const section = cargo.match(/^\[workspace\.package\]\s*\n([\s\S]*?)(?=^\[|$(?![\s\S]))/m)?.[1];
  return section?.match(/^version\s*=\s*"([^"]+)"/m)?.[1] ?? null;
}

// 带确定提交时间的 git 仓库：提交自身时间是 build_time 的第三级来源。
function gitFixture(date = '2026-01-02T03:04:05+00:00') {
  const root = mkdtempSync(join(tmpdir(), 'zio-npm-build-info-'));
  const run = (args) => execFileSync('git', args, {
    cwd: root,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...process.env, GIT_AUTHOR_DATE: date, GIT_COMMITTER_DATE: date },
  });
  writeFileSync(join(root, 'Cargo.toml'), '[workspace.package]\nversion = "0.2.0"\n');
  run(['init', '-b', 'main']);
  run(['add', 'Cargo.toml']);
  run(['-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', 'commit', '-m', 'fixture']);
  return root;
}

test('the committed identity file carries the whole contract', () => {
  const info = JSON.parse(readFileSync(join(pkgDir, 'build-info.json'), 'utf8'));
  assert.deepEqual(Object.keys(info), CONTRACT_FIELDS);
  assert.equal(info.name, 'zio');
  assert.equal(typeof info.version, 'string');
  // 拿不到的事实是占位串 "dev"（与 Rust 侧同一个字面量），不是 null。
  assert.ok(info.commit === UNKNOWN || COMMIT_HASH.test(info.commit), 'commit 不是 40/64 位 hex，也不是占位串');
  assert.ok(info.ref === UNKNOWN || (typeof info.ref === 'string' && info.ref.length > 0), 'ref 必须是分支/tag 或占位串');
  assert.ok(info.build_time === UNKNOWN || ISO_UTC.test(info.build_time), 'build_time 必须是 ISO-8601 UTC 或占位串');
  assert.equal(typeof info.target, 'string');
  assert.ok(info.target.length > 0);
  assert.equal(typeof info.profile, 'string');
  assert.ok(info.profile.length > 0);
  assert.ok(info.dirty === UNKNOWN || typeof info.dirty === 'boolean', 'dirty 必须是布尔或占位串');
});

test('the identity version is the workspace version, and so is the package', () => {
  const info = JSON.parse(readFileSync(join(pkgDir, 'build-info.json'), 'utf8'));
  assert.equal(info.version, workspaceVersion(repoRoot));
  assert.equal(info.version, manifest.version);
});

test('the files list points at an identity file that exists', () => {
  assert.ok(manifest.files.includes('build-info.json'), 'files 列表没有 build-info.json');
  assert.ok(
    readFileSync(join(pkgDir, 'build-info.json'), 'utf8').length > 0,
    'build-info.json 是空的',
  );
});

test('regenerating the identity twice gives the same answer', () => {
  const first = collectBuildInfo();
  const second = collectBuildInfo();
  assert.deepEqual(first, second);
  const out = mkdtempSync(join(tmpdir(), 'zio-npm-build-info-out-'));
  try {
    const a = join(out, 'a.json');
    const b = join(out, 'b.json');
    writeBuildInfo(repoRoot, process.env, a);
    writeBuildInfo(repoRoot, process.env, b);
    assert.equal(readFileSync(a, 'utf8'), readFileSync(b, 'utf8'));
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
});

test('the npm side and the site side read the same facts', () => {
  const env = { ...process.env };
  const npmSide = collectBuildInfo(repoRoot, env);
  const siteSide = getBuildInfo(repoRoot, env);
  for (const field of CONTRACT_FIELDS) {
    assert.deepEqual(npmSide[field], siteSide[field], `两侧的 ${field} 不一致`);
  }
});

test('the build time follows the same priority on the npm side', { skip: withoutGit }, () => {
  const root = gitFixture();
  try {
    assert.equal(collectBuildInfo(root, {}).build_time, '2026-01-02T03:04:05Z');
    // 1764399000 的真实对应是 2025-11-29T06:50:00Z；2026-11-17T07:30:00Z
    // 这个时刻对应的 epoch 是 1794900600。两者都与系统日历核对过。
    assert.equal(
      collectBuildInfo(root, { SOURCE_DATE_EPOCH: '1764399000' }).build_time,
      '2025-11-29T06:50:00Z',
    );
    assert.equal(
      collectBuildInfo(root, { SOURCE_DATE_EPOCH: '1794900600' }).build_time,
      '2026-11-17T07:30:00Z',
    );
    assert.equal(
      collectBuildInfo(root, {
        ZIO_BUILD_TIME: '2026-11-17T07:30:00Z',
        SOURCE_DATE_EPOCH: '1794900600',
      }).build_time,
      '2026-11-17T07:30:00Z',
    );
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('an unusable commit is never invented', { skip: withoutGit }, () => {
  const root = gitFixture();
  try {
    assert.equal(collectBuildInfo(root, { ZIO_BUILD_COMMIT: 'not-a-commit' }).commit, UNKNOWN);
    assert.equal(collectBuildInfo(root, { ZIO_BUILD_COMMIT: 'a'.repeat(39) }).commit, UNKNOWN);
    assert.equal(collectBuildInfo(root, { ZIO_BUILD_COMMIT: 'z'.repeat(40) }).commit, UNKNOWN);
    assert.equal(collectBuildInfo(root, { ZIO_BUILD_COMMIT: 'a'.repeat(40) }).commit, 'a'.repeat(40));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('a tree that cannot be judged is dirty=dev, not dirty=false', () => {
  const root = mkdtempSync(join(tmpdir(), 'zio-npm-build-info-bare-'));
  try {
    writeFileSync(join(root, 'Cargo.toml'), '[workspace.package]\nversion = "0.2.0"\n');
    assert.equal(collectBuildInfo(root, {}).dirty, UNKNOWN);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('regenerating the identity file twice gives the same bytes', { skip: withoutGit }, () => {
  // 身份文件是构建写出的产物，不是构建的输入：它被改写不算工作树脏，否则连跑
  // 两次生成脚本，第二次会把第一次的输出当成未提交修改，身份就变了。
  const root = gitFixture();
  try {
    const identity = join(root, 'contribs/node/zio-core/build-info.json');
    mkdirSync(join(root, 'contribs/node/zio-core'), { recursive: true });
    writeFileSync(identity, '{}\n');
    const run = (args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
    run(['add', '.']);
    run(['-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', 'commit', '-m', 'identity']);

    const first = writeBuildInfo(root, process.env, identity);
    const firstBytes = readFileSync(identity, 'utf8');
    const second = writeBuildInfo(root, process.env, identity);
    const secondBytes = readFileSync(identity, 'utf8');
    assert.deepEqual(second, first);
    assert.equal(secondBytes, firstBytes, '连跑两次生成的字节必须相同');
    assert.equal(first.dirty, false, '身份文件被改写不算工作树脏');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test('the commit time is UTC whatever the committer timezone is', { skip: withoutGit }, () => {
  // 提交时间是提交者本地时区下的同一瞬间；取 %ct 再转 UTC，同一个提交在任何
  // 时区构建都得到同一个字符串（%cI 会带 +08:00 这样的偏移，破坏可比性）。
  const root = gitFixture('2026-01-02T11:04:05+08:00');
  try {
    const info = collectBuildInfo(root, {});
    assert.equal(info.build_time, '2026-01-02T03:04:05Z');
    assert.ok(info.build_time.endsWith('Z'), 'build_time 必须以 Z 结尾');
    assert.ok(!info.build_time.includes('+'), 'build_time 不得带时区偏移');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
