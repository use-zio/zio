// 生成 npm 包内的构建产物身份：contribs/node/zio-core/build-info.json。
//
// 这份 JSON 的形状与站点侧（apps/site/src/lib/build-info.mjs）完全一致：名字、
// 版本、提交、来源 ref、构建时间、目标平台、构建 profile、工作区是否干净。
// 一个读取器不看产物来自哪里就能解析身份；站点页脚与 npm 包因此说的是同一
// 件事。
//
// 两条纪律贯穿全文件：
//
// 1. **绝不伪造。** 拿不到的事实就是占位串 "dev" —— 不是空串、更不是编出来的
//    提交号或时间。一个承认自己不知道来源的产物，好过一个声称了无法证明的
//    来源的产物。占位串与 Rust 侧（langs/core/src/build.rs）的 UNKNOWN 同一个
//    字面量：发布管线按 `info.build_time !== 'dev'` 判断「有没有打戳」，两侧
//    必须一致。
// 2. **时间只有一个会漂移的来源。** build_time 的四级来源里，前三级都与提
//    交绑定（管线注入 → SOURCE_DATE_EPOCH → 提交自身时间），只有最后一级是
//    墙钟；它也只在连提交时间都读不到时才被使用。
//
// 这个脚本不依赖网络：它只读工作树里的 git 事实与 Cargo.toml。发布管线在
// 打包前调用它（`npm run build:info`，或直接 node scripts/build-info.mjs），
// 产物文件同时提交进仓库，因此 npm 包的 files 列表永远指得到一个存在的文件。
//
// 调用方式（发布管线用）：
//
//   脚本路径：contribs/node/zio-core/scripts/build-info.mjs
//   cwd：不限 —— 仓库根与输出路径都由脚本自身位置推出（import.meta.url）；
//         从仓库根跑最直观：node contribs/node/zio-core/scripts/build-info.mjs
//   输出文件：contribs/node/zio-core/build-info.json（就地覆盖）
//   环境变量：ZIO_BUILD_COMMIT / ZIO_BUILD_REF / ZIO_BUILD_TIME /
//             ZIO_BUILD_TARGET / ZIO_BUILD_PROFILE / ZIO_BUILD_DIRTY /
//             SOURCE_DATE_EPOCH —— 管线有值就注入，没有就退回工作树事实。
//
//   例（release.yml 的 npm job，仓库根为工作目录）：
//     export ZIO_BUILD_COMMIT="${{ github.sha }}" \
//            ZIO_BUILD_REF="${{ needs.plan.outputs.tag }}" \
//            ZIO_BUILD_TIME="${{ steps.stamp.outputs.build_time }}"
//     node contribs/node/zio-core/scripts/build-info.mjs
//     cp contribs/node/zio-core/build-info.json dist/npm/
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const PROJECT_NAME = 'zio';
// 未知值的占位串：与 Rust 侧 `zio_core::build::UNKNOWN` 同一个字面量。
export const UNKNOWN = 'dev';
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
// 身份文件本身不算脏：它是构建写出的产物，不是构建的输入。它被改写（每次重新
// 生成都会改写）不算工作树脏，否则连跑两次生成脚本会得到不同的身份 —— 第一次
// 写出的文件被第二次当成未提交修改。站点侧（apps/site/src/lib/build-info.mjs）
// 用同一条规则，两边对账时读到的是同一件事。
const IDENTITY_FILE = 'contribs/node/zio-core/build-info.json';
// 构建写出的文件不算工作树脏：它们是构建的产物，不是构建的输入（身份文件与
// 站点构建期刷新的发行快照 fetch-release.mjs 同理）。与站点侧共用同一条规则。
const BUILD_WRITTEN_FILES = [
  IDENTITY_FILE,
  'apps/site/src/data/release-latest.json',
  'apps/site/public/wasm/zio_core.wasm',
  'apps/site/public/wasm/zio_core.js',
  'apps/site/public/wasm/zio_core.d.ts',
  'apps/site/public/wasm/zio_core.wasm.d.ts',
];

// 仓库根：从脚本自身位置推出（contribs/node/zio-core/scripts → 仓库根）。
export const repoRoot = fileURLToPath(new URL('../../../..', import.meta.url));
// 包内身份文件：contribs/node/zio-core/build-info.json
export const buildInfoPath = fileURLToPath(new URL('../build-info.json', import.meta.url));

// 收集身份事实。root 是仓库根，env 允许调用方注入管线变量（测试用）。
export function collectBuildInfo(root = repoRoot, env = process.env) {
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
  // 环境注入只在「非空」时才算数：Docker 的 ARG/ENV 链条会把未传的 ARG 以空
  // 串注入环境，空串不是事实，不能因为「环境里有这个键」就遮蔽 git 回退。
  const fromEnv = (name) => {
    const value = env[name];
    return typeof value === 'string' && value.trim() !== '' ? value.trim() : undefined;
  };
  const rawCommit = fromEnv('ZIO_BUILD_COMMIT') ?? git('rev-parse', 'HEAD');
  const commit = COMMIT_HASH.test(rawCommit ?? '') ? rawCommit : UNKNOWN;
  // ref 是分支名或 tag。优先级：管线注入的 ZIO_BUILD_REF → 站点旧键
  // ZIO_BUILD_BRANCH → 工作树的当前分支 → detached HEAD 上的上游分支 → HEAD
  // 上的 tag。
  const tag = (fromEnv('ZIO_BUILD_TAG') ?? git('tag', '--points-at', 'HEAD')) || null;
  const ref = firstNonEmpty(
    fromEnv('ZIO_BUILD_REF'),
    fromEnv('ZIO_BUILD_BRANCH'),
    git('branch', '--show-current'),
    upstreamBranch(git),
    tag?.split('\n')[0],
  ) ?? UNKNOWN;
  const dirtyEnv = fromEnv('ZIO_BUILD_DIRTY');
  const status = dirtyEnv ?? git('status', '--porcelain', '--untracked-files=normal');
  const dirty = dirtyEnv !== undefined
    ? status === 'true' ? true : status === 'false' ? false : UNKNOWN
    : dirtyFromStatus(status);
  return {
    name: PROJECT_NAME,
    version,
    commit,
    ref,
    build_time: resolveBuildTime(env, git),
    target: resolveTarget(env),
    profile: resolveProfile(env),
    dirty,
  };
}

// 写出身份文件，返回写入的内容。
export function writeBuildInfo(root = repoRoot, env = process.env, target = buildInfoPath) {
  const info = collectBuildInfo(root, env);
  writeFileSync(target, JSON.stringify(info, null, 2) + '\n');
  return info;
}

// build_time 的四级来源，顺序即优先级：
//
// 1. ZIO_BUILD_TIME —— 发布管线注入，最高优先。
// 2. SOURCE_DATE_EPOCH —— Unix 秒，可复现构建的约定。
// 3. git log -1 --format=%ct —— 提交自身时间（Unix 秒）；与 commit 绑定，同一
//    个提交永远是同一个时间。用 %ct 而不是 %cI：%cI 带提交者的本地时区偏移
//    （如 2026-11-17T15:14:17+08:00），同一个提交在不同时区构建会得到不同的
//    字符串，破坏可比性与排序；取 Unix 秒再转 UTC，输出恒为 Z 形式。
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
  const commitTime = git('log', '-1', '--format=%ct');
  if (commitTime && /^-?\d+$/.test(commitTime)) {
    const stamp = epochToIsoUtc(Number(commitTime));
    if (stamp) return stamp;
  }
  return epochToIsoUtc(Math.floor(Date.now() / 1000)) ?? UNKNOWN;
}

// 目标平台：管线注入的 ZIO_BUILD_TARGET 优先，否则按构建这台机器推导。
function resolveTarget(env) {
  const injected = firstNonEmpty(env.ZIO_BUILD_TARGET);
  if (injected) return injected;
  const platform = PLATFORM_NAMES[process.platform] ?? process.platform;
  const arch = ARCH_NAMES[process.arch] ?? process.arch;
  return `${platform}-${arch}`;
}

// 构建 profile：npm 资产不是 cargo 产物，没有 cargo profile 可言，默认
// "release" —— npm 包不存在 debug 变体，标成 debug 会误导；发布管线仍可用
// ZIO_BUILD_PROFILE 覆盖。
function resolveProfile(env) {
  return firstNonEmpty(env.ZIO_BUILD_PROFILE) ?? 'release';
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
// 时是占位串 UNKNOWN，不是 false —— 「没检查过」与「检查过，干净的」是两件事。
//
// porcelain 每行的格式是「两个状态字符 + 一个空格 + 路径」，重命名是
// 「旧路径 -> 新路径」。身份文件自身不算脏（见 IDENTITY_FILE）。
function dirtyFromStatus(status) {
  if (status === null) return UNKNOWN;
  const lines = status.split('\n').filter((line) => line.trim() !== '');
  const relevant = lines.filter((line) => !isIdentityEntry(line));
  return relevant.length > 0;
}

// 剥掉 porcelain 行的状态码，取出路径。git 的输出在这里被 trim 过，首行的
// 状态码少了一个空格，所以用正则剥而不是按固定下标切。
function isIdentityEntry(line) {
  const path = line.replace(/^\s*\S+\s+/, '');
  return BUILD_WRITTEN_FILES.some((file) => path === file
    || path.startsWith(`${file} -> `)
    || path.endsWith(` -> ${file}`));
}

// detached HEAD（部署 checkout 到某个提交、不在分支上）时的分支名：问 HEAD
// 落在 origin 的哪个远端分支上。只认「HEAD 恰好等于某远端分支尖端」的答案，
// name-rev 给出的 `~n`/`^n` 形式（HEAD 在分支尖端之前）不折算 —— 报一个不是
// HEAD 所在的分支名就是伪造。
function upstreamBranch(git) {
  // clone 在 refs/remotes/origin/HEAD 记录默认远端分支：先读符号引用拿到它指
  // 向的真身，再问 HEAD 是否恰好落在那个分支尖端上。没有 origin/HEAD 的布局
  // 退回全模式扫描（name-rev 单输出可能落在 origin/HEAD 上，那段答案被过滤）。
  const head = git('symbolic-ref', '--short', 'refs/remotes/origin/HEAD');
  const pattern = head && head.startsWith('origin/')
    ? `refs/remotes/${head}`
    : 'refs/remotes/origin/*';
  const name = git('name-rev', '--name-only', `--refs=${pattern}`, 'HEAD');
  // 无法命名时 name-rev 回显输入（"HEAD"）或报 "undefined"——都不是分支名；
  // `~n`/`^n` 形式说明 HEAD 在分支尖端之前，报一个不是 HEAD 所在的分支名是伪
  // 造，宁可是占位串。
  if (!name || name === 'undefined' || name.endsWith('/HEAD')
    || name.includes('~') || name.includes('^')) return null;
  return name.replace(/^remotes\/origin\//, '') || null;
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

// 直接执行时写出身份文件；被导入时不产生副作用。
if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const info = writeBuildInfo();
  console.log(
    `build-info.json: ${info.name} ${info.version} · ref ${info.ref ?? '未知'} · ` +
    `commit ${info.commit?.slice(0, 8) ?? '未知'} · 构建 ${info.build_time ?? '未知'} · ` +
    `${info.target} · ${info.profile}${info.dirty === true ? ' · 含未提交修改' : ''}`,
  );
}
