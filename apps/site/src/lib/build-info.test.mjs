import assert from 'node:assert/strict';
import { mkdirSync, mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { execFileSync } from 'node:child_process';
import { test } from 'node:test';
import { getBuildInfo, UNKNOWN } from './build-info.mjs';

// 合同形状：站点与 npm 包（contribs/node/zio-core/build-info.json）共用同一组
// 字段名，一个读取器可以不看来源就解析任一产物的身份。
const CONTRACT_FIELDS = ['name', 'version', 'commit', 'ref', 'build_time', 'target', 'profile', 'dirty'];
// 构建时间统一为秒精度的 UTC ISO-8601：没有毫秒，没有时区偏移。
const ISO_UTC = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/;

// 站点镜像的构建环境可能没有 git（.dockerignore 排除了 .git，基础镜像也未必
// 带 git）。没有 git 时，与工作树事实相关的用例跳过，而不是让构建挂掉。
const hasGit = (() => {
  try {
    execFileSync('git', ['--version'], { stdio: ['ignore', 'pipe', 'ignore'] });
    return true;
  } catch {
    return false;
  }
})();
const withoutGit = hasGit ? false : '环境没有 git，跳过';

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'zio-build-info-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  writeFileSync(join(root, 'Cargo.toml'), '[workspace.package]\nversion = "0.2.0"\n');
  return root;
}

// 带确定提交时间的 git 仓库：提交自身时间是 build_time 的第三级来源，钉住它
// 才能断言优先级的次序，而不是断言“某个看起来像时间的东西”。
function gitFixture(t, date = '2026-01-02T03:04:05+00:00') {
  const root = fixture(t);
  const run = (args) => execFileSync('git', args, {
    cwd: root,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...process.env, GIT_AUTHOR_DATE: date, GIT_COMMITTER_DATE: date },
  });
  run(['init', '-b', 'main']);
  run(['add', 'Cargo.toml']);
  run(['-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', 'commit', '-m', 'fixture']);
  return { root, run };
}

test('only a matching clean tagged commit is a release', { skip: withoutGit }, (t) => {
  const root = fixture(t);
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
  git('init', '-b', 'main');
  git('add', 'Cargo.toml');
  git('-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', 'commit', '-m', 'fixture');
  git('tag', 'v0.1.0');
  assert.equal(getBuildInfo(root, {}).release, false);
  git('tag', '-d', 'v0.1.0');
  git('tag', 'v0.2.0');
  assert.equal(getBuildInfo(root, {}).release, true);
  writeFileSync(join(root, 'Cargo.toml'), '[workspace.package]\nversion = "0.2.0"\n# modified\n');
  const modified = getBuildInfo(root, {});
  assert.equal(modified.release, false);
  assert.equal(modified.dirty, true);
});

test('archives expose missing provenance; CI metadata restores it without Git', (t) => {
  const root = fixture(t);
  const archive = getBuildInfo(root, {});
  // 拿不到的事实是占位串 "dev"（与 Rust 侧同一个字面量），不是 null：发布管线
  // 按 `!== 'dev'` 判断有没有打戳，两侧必须一致。
  assert.equal(archive.commit, UNKNOWN);
  assert.equal(archive.ref, UNKNOWN);
  assert.equal(archive.dirty, UNKNOWN);
  assert.equal(archive.release, false);
  const commit = 'a'.repeat(40);
  const ci = getBuildInfo(root, { ZIO_BUILD_COMMIT: commit, ZIO_BUILD_BRANCH: 'release/0.2', ZIO_BUILD_TAG: 'v0.2.0', ZIO_BUILD_DIRTY: 'false' });
  assert.equal(ci.release, true);
  assert.equal(ci.commit, commit);
  assert.equal(ci.ref, 'release/0.2');
  assert.equal(getBuildInfo(root, { ZIO_BUILD_COMMIT: 'not-a-commit', ZIO_BUILD_TAG: 'v0.2.0', ZIO_BUILD_DIRTY: 'false' }).release, false);
});

test('alpha builds are not presented as stable releases', (t) => {
  const root = fixture(t);
  for (const [version, prerelease] of [['0.4.0', false], ['0.4.1', false], ['0.5.0-alpha.1', true]]) {
    writeFileSync(join(root, 'Cargo.toml'), `[workspace.package]\nversion = "${version}"\n`);
    const env = { ZIO_BUILD_COMMIT: 'a'.repeat(40), ZIO_BUILD_TAG: `v${version}`, ZIO_BUILD_DIRTY: 'false' };
    const tagged = getBuildInfo(root, env);
    assert.equal(tagged.release, true);
    assert.equal(tagged.prerelease, prerelease);
    const dirty = getBuildInfo(root, { ...env, ZIO_BUILD_DIRTY: 'true' });
    assert.equal(dirty.release, false);
    assert.equal(dirty.prerelease, false);
  }
});

test('the provenance carries every contracted field', { skip: withoutGit }, (t) => {
  const { root } = gitFixture(t);
  const info = getBuildInfo(root, {});
  for (const field of CONTRACT_FIELDS) {
    assert.ok(field in info, `身份缺少合同字段 ${field}`);
  }
  assert.equal(info.name, 'zio');
  assert.equal(info.version, '0.2.0');
  assert.match(info.commit, /^[a-f\d]{40}$/i);
  assert.equal(info.ref, 'main');
  assert.match(info.build_time, ISO_UTC);
  assert.equal(typeof info.target, 'string');
  assert.ok(info.target.length > 0);
  assert.equal(typeof info.profile, 'string');
  assert.ok(info.profile.length > 0);
  assert.equal(typeof info.dirty, 'boolean');
});

test('the build time follows the fixed priority', { skip: withoutGit }, (t) => {
  const { root } = gitFixture(t);
  // 3) 提交自身时间（取 Unix 秒再转 UTC，恒为 Z 形式）
  assert.equal(getBuildInfo(root, {}).build_time, '2026-01-02T03:04:05Z');
  // 2) SOURCE_DATE_EPOCH（可复现构建约定）压过提交时间。
  //    1764399000 的真实对应是 2025-11-29T06:50:00Z（与系统日历核对过）；
  //    2026-11-17T07:30:00Z 这个时刻对应的 epoch 是 1794900600。
  assert.equal(
    getBuildInfo(root, { SOURCE_DATE_EPOCH: '1764399000' }).build_time,
    '2025-11-29T06:50:00Z',
  );
  assert.equal(
    getBuildInfo(root, { SOURCE_DATE_EPOCH: '1794900600' }).build_time,
    '2026-11-17T07:30:00Z',
  );
  // 1) 管线注入的 ZIO_BUILD_TIME 压过一切
  assert.equal(
    getBuildInfo(root, { ZIO_BUILD_TIME: '2026-11-17T07:30:00Z', SOURCE_DATE_EPOCH: '1764399000' }).build_time,
    '2026-11-17T07:30:00Z',
  );
  // 注入的时间不是 ISO-8601 时不冒充时间：退到下一级来源
  assert.equal(
    getBuildInfo(root, { ZIO_BUILD_TIME: 'not-a-time' }).build_time,
    '2026-01-02T03:04:05Z',
  );
  // 没有 git、没有管线的裸目录：墙钟兜底，仍然是合同形状
  const bare = getBuildInfo(fixture(t), {});
  assert.match(bare.build_time, ISO_UTC);
});

test('an unusable commit is never invented', { skip: withoutGit }, (t) => {
  const { root } = gitFixture(t);
  assert.equal(getBuildInfo(root, { ZIO_BUILD_COMMIT: 'not-a-commit' }).commit, UNKNOWN);
  assert.equal(getBuildInfo(root, { ZIO_BUILD_COMMIT: 'a'.repeat(39) }).commit, UNKNOWN);
  assert.equal(getBuildInfo(root, { ZIO_BUILD_COMMIT: 'z'.repeat(40) }).commit, UNKNOWN);
  assert.equal(getBuildInfo(root, { ZIO_BUILD_COMMIT: 'a'.repeat(40) }).commit, 'a'.repeat(40));
  assert.equal(getBuildInfo(root, { ZIO_BUILD_COMMIT: 'a'.repeat(64) }).commit, 'a'.repeat(64));
});

test('the ref is the branch, and the tag answers when there is no branch', { skip: withoutGit }, (t) => {
  const { root, run } = gitFixture(t);
  assert.equal(getBuildInfo(root, {}).ref, 'main');
  run(['tag', 'v0.2.0']);
  run(['checkout', '--detach', 'HEAD']);
  assert.equal(getBuildInfo(root, {}).ref, 'v0.2.0');
  // 管线注入优先于工作树事实
  assert.equal(getBuildInfo(root, { ZIO_BUILD_REF: 'v9.9.9' }).ref, 'v9.9.9');
  assert.equal(getBuildInfo(root, { ZIO_BUILD_BRANCH: 'release/0.2' }).ref, 'release/0.2');
});

test('a detached checkout on an upstream branch resolves the branch name', { skip: withoutGit }, (t) => {
  // 部署工具（Dokploy）拉取分支后 checkout 到最新提交：HEAD 脱离分支但等于
  // origin/main 尖端。此时 `branch --show-current` 为空，ref 应从上游分支
  // 解析回 "main"，而不是降级成占位串。
  const { root, run } = gitFixture(t);
  run(['clone', '--bare', root, join(root, 'origin.git')]);
  const work = mkdtempSync(join(tmpdir(), 'zio-build-info-work-'));
  t.after(() => rmSync(work, { recursive: true, force: true }));
  run(['clone', join(root, 'origin.git'), work]);
  const sha = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: work, encoding: 'utf8' }).trim();
  execFileSync('git', ['checkout', '--detach', sha], { cwd: work, stdio: ['ignore', 'pipe', 'pipe'] });
  assert.equal(getBuildInfo(work, {}).ref, 'main');
  // HEAD 落在分支尖端之前（~n 形式）不折算：报一个不是 HEAD 所在的分支名是
  // 伪造，宁可是占位串。
  writeFileSync(join(work, 'Cargo.toml'), '[workspace.package]\nversion = "0.2.0"\n# ahead\n');
  execFileSync('git', ['-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
    '-c', 'commit.gpgsign=false', 'commit', '-am', 'ahead'],
  { cwd: work, stdio: ['ignore', 'pipe', 'pipe'] });
  assert.equal(getBuildInfo(work, {}).ref, UNKNOWN);
});

test('an empty-string injection is no injection at all', { skip: withoutGit }, (t) => {
  // Docker 的 ARG/ENV 链条把未传的 ARG 以空串注入环境。空串不是事实：它不能
  // 因为「环境里有这个键」就遮蔽 git 回退，否则部署镜像里 git 在手也拿到
  // 占位串（线上「Git 构建信息不可用」的根因之一）。
  const { root } = gitFixture(t);
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
  const info = getBuildInfo(root, {
    ZIO_BUILD_COMMIT: '',
    ZIO_BUILD_BRANCH: '',
    ZIO_BUILD_TAG: '',
    ZIO_BUILD_DIRTY: '',
  });
  assert.match(info.commit, /^[a-f\d]{40}$/i, '空串注入后 commit 应回退到 git 事实');
  assert.equal(info.ref, 'main');
  assert.equal(info.dirty, false, '空串注入后 dirty 应回到真实状态判定');
  assert.equal(info.commit, git('rev-parse', 'HEAD'));
});

test('a tree that cannot be judged is dirty=dev, not dirty=false', (t) => {
  const root = fixture(t);
  assert.equal(getBuildInfo(root, {}).dirty, UNKNOWN);
});

test('the identity file itself does not make the tree dirty', { skip: withoutGit }, (t) => {
  const { root, run } = gitFixture(t);
  // 身份文件（npm 包的 build-info.json）是构建写出的产物，不是构建的输入：
  // 它被改写不算工作树脏，否则生成脚本连跑两次会得到不同的身份。站点构建期
  // 刷新的发行快照（fetch-release.mjs 写 release-latest.json）同理。
  mkdirSync(join(root, 'contribs/node/zio-core'), { recursive: true });
  mkdirSync(join(root, 'apps/site/src/data'), { recursive: true });
  writeFileSync(join(root, 'contribs/node/zio-core/build-info.json'), '{}\n');
  writeFileSync(join(root, 'apps/site/src/data/release-latest.json'), '{}\n');
  run(['add', '.']);
  run(['-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', 'commit', '-m', 'identity']);
  assert.equal(getBuildInfo(root, {}).dirty, false);
  writeFileSync(join(root, 'contribs/node/zio-core/build-info.json'), '{"changed":true}\n');
  assert.equal(getBuildInfo(root, {}).dirty, false, '身份文件被改写不算工作树脏');
  writeFileSync(join(root, 'apps/site/src/data/release-latest.json'), '{"refreshed":true}\n');
  assert.equal(getBuildInfo(root, {}).dirty, false, '构建期刷新的发行快照不算工作树脏');
  writeFileSync(join(root, 'Cargo.toml'), '[workspace.package]\nversion = "0.2.0"\n# 改动\n');
  assert.equal(getBuildInfo(root, {}).dirty, true, '别的文件被改动仍然算脏');
});

test('the commit time is UTC whatever the committer timezone is', { skip: withoutGit }, (t) => {
  // 提交时间是提交者本地时区下的同一瞬间；取 %ct 再转 UTC，同一个提交在任何
  // 时区构建都得到同一个字符串（%cI 会带 +08:00 这样的偏移，破坏可比性）。
  const { root } = gitFixture(t, '2026-01-02T11:04:05+08:00');
  const info = getBuildInfo(root, {});
  assert.equal(info.build_time, '2026-01-02T03:04:05Z');
  assert.ok(info.build_time.endsWith('Z'), 'build_time 必须以 Z 结尾');
  assert.ok(!info.build_time.includes('+'), 'build_time 不得带时区偏移');
});
