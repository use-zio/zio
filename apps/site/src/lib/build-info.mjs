import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

// 构建产物身份（build provenance）：这份 JSON 形状在站点与 npm 包
// （contribs/node/zio-core/build-info.json）之间共用，一个读取器不看来源就能
// 解析任一产物的身份。
//
// 两条纪律贯穿全文件：
//
// 1. **绝不伪造。** 拿不到的事实就是 null —— 不是 false、不是空串、更不是编
//    出来的提交号或时间。一个承认自己不知道来源的产物，好过一个声称了无法
//    证明的来源的产物。
// 2. **时间只有一个会漂移的来源。** build_time 的四级来源里，前三级都与提
//    交绑定（管线注入 → SOURCE_DATE_EPOCH → 提交自身时间），只有最后一级是
//    墙钟；它也只在连提交时间都读不到时才被使用。
//
// `dirty` 在判不出来时是 null 而不是 false：「没检查过」与「检查过，干净的」
// 是两件事，不能互相冒充。
const PROJECT_NAME = 'zio';
const COMMIT_HASH = /^(?:[a-f\d]{40}|[a-f\d]{64})$/i;
// 构建时间统一为秒精度的 UTC ISO-8601：没有毫秒，没有时区偏移。
const ISO_UTC = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$/;
const PLATFORM_NAMES = {
  darwin: 'macos',
  linux: 'linux',
  win32: 'windows',
  freebsd: 'freebsd',
  openbsd: 'openbsd',
  netbsd: 'netbsd',
  sunos: 'sunos',
};
const ARCH_NAMES = {
  x64: 'x86_64',
  arm64: 'arm64',
  ia32: 'i686',
  ppc64: 'ppc64',
  s390x: 's390x',
  riscv64: 'riscv64',
};
// npm 包的 build-info.json 就是身份文件本身：它是构建写出的产物，不是构建的
// 输入。它被改写（每次重新生成都会改写）不算工作树脏，否则生成脚本会把自己的
// 输出算成未提交修改，连跑两次得到的身份就不同了。站点侧与 npm 侧用同一条
// 规则，两边对账时读到的是同一件事。
const IDENTITY_FILE = 'contribs/node/zio-core/build-info.json';

export function getBuildInfo(root, env = process.env) {
  const cargo = readFileSync(join(root, 'Cargo.toml'), 'utf8');
  const workspace = cargo.match(/^\[workspace\.package\]\s*\n([\s\S]*?)(?=^\[|$(?![\s\S]))/m)?.[1];
  const version = workspace?.match(/^version\s*=\s*"([^"]+)"/m)?.[1];
  if (!version) throw new Error('Missing workspace package version in Cargo.toml');
  const git = (...args) => {
    try {
      return execFileSync('git', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
    } catch {
      return null;
    }
  };
  const rawCommit = env.ZIO_BUILD_COMMIT ?? git('rev-parse', 'HEAD');
  const commit = COMMIT_HASH.test(rawCommit ?? '') ? rawCommit : null;
  const tag = (env.ZIO_BUILD_TAG ?? git('tag', '--points-at', 'HEAD')) || null;
  // ref 是分支名或 tag。优先级：管线注入的 ZIO_BUILD_REF（发布管线给的是
  // tag）→ 站点旧键 ZIO_BUILD_BRANCH → 工作树的当前分支 → HEAD 上的 tag。
  const ref = firstNonEmpty(
    env.ZIO_BUILD_REF,
    env.ZIO_BUILD_BRANCH,
    git('branch', '--show-current'),
    tag?.split('\n')[0],
  );
  const status = env.ZIO_BUILD_DIRTY ?? git('status', '--porcelain', '--untracked-files=normal');
  const dirty = env.ZIO_BUILD_DIRTY !== undefined
    ? status === 'true' ? true : status === 'false' ? false : null
    : dirtyFromStatus(status);
  const buildTime = resolveBuildTime(env, git);
  const target = resolveTarget(env);
  const profile = resolveProfile(env);
  const release = !!commit && dirty === false && !!tag?.split('\n').includes(`v${version}`);
  const prerelease = release && version.includes('-');
  return {
    name: PROJECT_NAME,
    version,
    commit,
    ref,
    build_time: buildTime,
    target,
    profile,
    dirty,
    tag,
    release,
    prerelease,
  };
}

// build_time 的四级来源，顺序即优先级：
//
// 1. ZIO_BUILD_TIME —— 发布管线注入，最高优先。
// 2. SOURCE_DATE_EPOCH —— Unix 秒，可复现构建的约定。
// 3. git log -1 --format=%cI —— 提交自身时间；与 commit 绑定，同一个提交
//    永远是同一个时间。
// 4. 墙钟 —— 唯一会漂移的来源：两次构建可能得到不同结果，前三级都不会。
//
// 注入的时间若不是 ISO-8601，就不是时间：忽略它并退到下一级，而不是把它
// 原样传出去冒充一个时间戳。
function resolveBuildTime(env, git) {
  const injected = firstNonEmpty(env.ZIO_BUILD_TIME);
  if (injected) {
    const stamp = toIsoUtc(injected);
    if (stamp) return stamp;
    console.warn(`[build-info] ZIO_BUILD_TIME 不是 ISO-8601 UTC 时间，忽略：${injected}`);
  }
  const epoch = firstNonEmpty(env.SOURCE_DATE_EPOCH);
  if (epoch && /^-?\d+$/.test(epoch)) {
    const stamp = epochToIsoUtc(Number(epoch));
    if (stamp) return stamp;
  }
  const commitTime = git('log', '-1', '--format=%cI');
  if (commitTime) {
    const stamp = toIsoUtc(commitTime);
    if (stamp) return stamp;
  }
  return epochToIsoUtc(Math.floor(Date.now() / 1000));
}

// 目标平台：管线注入的 ZIO_BUILD_TARGET 优先，否则按构建这台机器推导。
function resolveTarget(env) {
  const injected = firstNonEmpty(env.ZIO_BUILD_TARGET);
  if (injected) return injected;
  const platform = PLATFORM_NAMES[process.platform] ?? process.platform;
  const arch = ARCH_NAMES[process.arch] ?? process.arch;
  return `${platform}-${arch}`;
}

// 构建 profile：站点与 npm 资产不是 cargo 产物，没有 cargo profile 可言，
// 默认取合同规定的 "debug"；发布管线用 ZIO_BUILD_PROFILE=release 把它改写
// 成事实。
function resolveProfile(env) {
  return firstNonEmpty(env.ZIO_BUILD_PROFILE) ?? 'debug';
}

// 第一个非空字符串；全空则 null（不返回空串冒充“有值”）。
function firstNonEmpty(...values) {
  for (const value of values) {
    const text = typeof value === 'string' ? value.trim() : '';
    if (text) return text;
  }
  return null;
}

// git status --porcelain 的输出 → 工作树脏不脏。判不出来（拿不到 git 输出）
// 时是 null，不是 false。
//
// porcelain 每行的格式是「两个状态字符 + 一个空格 + 路径」，重命名是
// 「旧路径 -> 新路径」。身份文件自身不算脏（见 IDENTITY_FILE）。
function dirtyFromStatus(status) {
  if (status === null) return null;
  const lines = status.split('\n').filter((line) => line.trim() !== '');
  const relevant = lines.filter((line) => !isIdentityEntry(line));
  return relevant.length > 0;
}

// 剥掉 porcelain 行的状态码，取出路径。git 的输出在这里被 trim 过，首行的
// 状态码少了一个空格，所以用正则剥而不是按固定下标切。
function isIdentityEntry(line) {
  const path = line.replace(/^\s*\S+\s+/, '');
  return path === IDENTITY_FILE
    || path.startsWith(`${IDENTITY_FILE} -> `)
    || path.endsWith(` -> ${IDENTITY_FILE}`);
}

// Unix 秒 → 秒精度的 UTC ISO-8601。
function epochToIsoUtc(seconds) {
  if (!Number.isFinite(seconds)) return null;
  const date = new Date(seconds * 1000);
  if (Number.isNaN(date.getTime())) return null;
  return date.toISOString().replace(/\.\d{3}Z$/, 'Z');
}

// 任意 ISO-8601 写法 → 秒精度的 UTC ISO-8601；认不出来就 null。
function toIsoUtc(value) {
  if (ISO_UTC.test(value)) return value.replace(/\.\d+Z$/, 'Z');
  const parsed = Date.parse(value);
  if (Number.isNaN(parsed)) return null;
  return epochToIsoUtc(Math.floor(parsed / 1000));
}
