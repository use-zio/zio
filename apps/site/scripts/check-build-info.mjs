// 站点侧构建产物身份的合同校验。
//
// 这是 `bun run build` 的前置门：身份写错时，产物就带着错的身份发布，比没有
// 身份更糟 —— 后者至少不声称任何来源。
//
// 校验的内容：
//
// - getBuildInfo 输出的字段齐全、类型正确（拿不到的事实是 null，不是假值）
// - version 等于仓库 Cargo.toml 的 workspace version
// - build_time 是秒精度的 UTC ISO-8601
// - build_time 的四级来源优先级：ZIO_BUILD_TIME → SOURCE_DATE_EPOCH →
//   提交自身时间 → 墙钟
// - ZIO_BUILD_COMMIT 注入非法值时 commit 是 null（不伪造）
// - 页脚读的是 ref 而不是旧的 branch 键
//
// 用法：node apps/site/scripts/check-build-info.mjs（退出码非 0 即未通过）。
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { getBuildInfo } from '../src/lib/build-info.mjs';

const siteRoot = fileURLToPath(new URL('../', import.meta.url));
const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));

// 合同字段：站点与 npm 包（contribs/node/zio-core/build-info.json）共用。
const CONTRACT_FIELDS = ['name', 'version', 'commit', 'ref', 'build_time', 'target', 'profile', 'dirty'];
const ISO_UTC = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/;
const COMMIT_HASH = /^(?:[a-f\d]{40}|[a-f\d]{64})$/i;

const failures = [];
const skipped = [];
const check = (name, fn) => {
  try {
    fn();
    console.log(`PASS ${name}`);
  } catch (error) {
    failures.push(name);
    console.error(`FAIL ${name}: ${error.message}`);
  }
};

// 站点镜像的构建环境可能没有 git（.dockerignore 排除了 .git，基础镜像也未必
// 带 git）。没有 git 时，与工作树事实相关的检查跳过，而不是让构建挂掉。
const hasGit = (() => {
  try {
    execFileSync('git', ['--version'], { stdio: ['ignore', 'pipe', 'ignore'] });
    return true;
  } catch {
    return false;
  }
})();
const checkWithGit = (name, fn) => {
  if (!hasGit) {
    skipped.push(name);
    console.log(`SKIP ${name}（环境没有 git）`);
    return;
  }
  check(name, fn);
};

// 独立解析 Cargo.toml 的 workspace version：校验脚本不复用被校验的那段解析
// 逻辑，否则两边一起错时校验会一起通过。
function workspaceVersion(root) {
  const cargo = readFileSync(join(root, 'Cargo.toml'), 'utf8');
  const section = cargo.match(/^\[workspace\.package\]\s*\n([\s\S]*?)(?=^\[|$(?![\s\S]))/m)?.[1];
  return section?.match(/^version\s*=\s*"([^"]+)"/m)?.[1] ?? null;
}

// 带确定提交时间的 git 仓库：提交自身时间是 build_time 的第三级来源，钉住它
// 才能断言优先级，而不是断言“某个看起来像时间的东西”。
function gitFixture(date = '2026-01-02T03:04:05+00:00') {
  const root = mkdtempSync(join(tmpdir(), 'zio-build-info-check-'));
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

const live = getBuildInfo(repoRoot);

check('身份字段齐全且类型正确', () => {
  for (const field of CONTRACT_FIELDS) {
    assert.ok(field in live, `缺少合同字段 ${field}`);
  }
  assert.equal(live.name, 'zio');
  assert.equal(typeof live.version, 'string');
  assert.ok(live.commit === null || COMMIT_HASH.test(live.commit), 'commit 不是 40/64 位 hex，也不是 null');
  assert.ok(live.ref === null || typeof live.ref === 'string', 'ref 必须是字符串或 null');
  assert.ok(live.build_time === null || typeof live.build_time === 'string', 'build_time 必须是字符串或 null');
  assert.equal(typeof live.target, 'string');
  assert.ok(live.target.length > 0, 'target 不能为空');
  assert.equal(typeof live.profile, 'string');
  assert.ok(live.profile.length > 0, 'profile 不能为空');
  assert.ok(live.dirty === null || typeof live.dirty === 'boolean', 'dirty 必须是布尔或 null');
});

check('version 等于 Cargo.toml 的 workspace version', () => {
  assert.equal(live.version, workspaceVersion(repoRoot));
  assert.equal(live.version, '0.6.0');
});

check('build_time 是秒精度的 UTC ISO-8601', () => {
  assert.match(live.build_time, ISO_UTC);
});

checkWithGit('ZIO_BUILD_TIME 优先于提交自身时间', () => {
  const root = gitFixture();
  try {
    const fromCommit = getBuildInfo(root, {});
    assert.equal(fromCommit.build_time, '2026-01-02T03:04:05Z');
    const injected = getBuildInfo(root, { ZIO_BUILD_TIME: '2026-11-17T07:30:00Z' });
    assert.equal(injected.build_time, '2026-11-17T07:30:00Z');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

checkWithGit('SOURCE_DATE_EPOCH 产出对应的 ISO 时间', () => {
  const root = gitFixture();
  try {
    // 1764399000 的真实对应是 2025-11-29T06:50:00Z；2026-11-17T07:30:00Z
    // 这个时刻对应的 epoch 是 1794900600。两者都与系统日历核对过。
    assert.equal(
      getBuildInfo(root, { SOURCE_DATE_EPOCH: '1764399000' }).build_time,
      '2025-11-29T06:50:00Z',
    );
    assert.equal(
      getBuildInfo(root, { SOURCE_DATE_EPOCH: '1794900600' }).build_time,
      '2026-11-17T07:30:00Z',
    );
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

checkWithGit('ZIO_BUILD_TIME 优先于 SOURCE_DATE_EPOCH', () => {
  const root = gitFixture();
  try {
    const info = getBuildInfo(root, {
      ZIO_BUILD_TIME: '2026-11-17T07:30:00Z',
      SOURCE_DATE_EPOCH: '1794900600',
    });
    assert.equal(info.build_time, '2026-11-17T07:30:00Z');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

checkWithGit('非法的 ZIO_BUILD_COMMIT 不会变成假提交号', () => {
  const root = gitFixture();
  try {
    assert.equal(getBuildInfo(root, { ZIO_BUILD_COMMIT: 'not-a-commit' }).commit, null);
    assert.equal(getBuildInfo(root, { ZIO_BUILD_COMMIT: 'a'.repeat(39) }).commit, null);
    assert.equal(getBuildInfo(root, { ZIO_BUILD_COMMIT: 'z'.repeat(40) }).commit, null);
    assert.equal(getBuildInfo(root, { ZIO_BUILD_COMMIT: 'a'.repeat(40) }).commit, 'a'.repeat(40));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

check('判不出脏不脏时是 null 而不是 false', () => {
  const root = mkdtempSync(join(tmpdir(), 'zio-build-info-check-'));
  try {
    writeFileSync(join(root, 'Cargo.toml'), '[workspace.package]\nversion = "0.2.0"\n');
    assert.equal(getBuildInfo(root, {}).dirty, null);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

check('页脚读的是 ref 而不是旧的 branch 键', () => {
  const layout = readFileSync(join(siteRoot, 'src/layouts/Base.astro'), 'utf8');
  assert.ok(layout.includes('buildInfo.ref'), '页脚没有读 buildInfo.ref');
  assert.ok(!layout.includes('buildInfo.branch'), '页脚仍在读旧的 buildInfo.branch');
  assert.ok(
    layout.includes("buildInfo.ref ?? (buildInfo.commit ? 'detached HEAD' : '信息不可用')"),
    '页脚的 ref 兜底文案不对',
  );
});

check('页脚在构建时间存在时才显示它', () => {
  const layout = readFileSync(join(siteRoot, 'src/layouts/Base.astro'), 'utf8');
  assert.ok(
    layout.includes('buildInfo.build_time ?'),
    '页脚没有对 build_time 做存在性判断（缺失时会显示空行）',
  );
});

if (failures.length > 0) {
  console.error(`\n${failures.length} 项构建产物身份合同未通过`);
  process.exit(1);
}
const skippedNote = skipped.length > 0 ? `（${skipped.length} 项因环境无 git 跳过）` : '';
console.log(`\n构建产物身份合同全部通过${skippedNote}`);
