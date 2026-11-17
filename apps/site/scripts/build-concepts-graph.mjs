// 概念图谱构建脚本：apps/site/content/concepts/**.org + apps/site/content/experiments/**.org
// → public/data/concepts-graph.json
//
// 数据模型（头关键字冻结，ADR-047 默认 Org；ADR-048：概念关系是站点应用扩展）：
//   概念文件 concepts/<version>/<lang>/<id>.org——#+ID（kebab-case，跨语言/版本
//   不变）、#+VERSION（v1/v2，…）、#+LANG（zh|en）、#+TITLE、#+REVISION（语言各自
//   递增）、#+RELATIONS（逗号分隔的 kind: target 出边，kind ∈ contains|prerequisite|
//   related|contrast）、#+EXPERIMENTS（附着实验 id 列表）。翻译共享概念 ID 与结构，
//   正文各有修订。版本演化：某版本的概念集 = 该版本文件 ∪ 未被改写的低版本文件
//   （回退解析）；结构性变化（rename/split/delete）经 concepts/version-maps.org 的
//   显式映射条目处理（计划 §7.1），不按标题猜迁移。
//   实验文件 experiments/<lang>/<id>.org——#+ID、#+CONCEPT、#+LANG、#+TITLE、
//   #+RESET（重置语义）、#+INIT_ENV（初始环境来源）；正文步骤是 `** 步骤 N：`／
//   `** Step N:` 节，每步必须含 zio 代码块与非空「预期观察／Expected observation」。
//
// 构建期校验（fail-closed，沿 build-map-graph.mjs 先例——地图一致性是构建合同）：
//   ID/文件名/目录三方一致且唯一；翻译两侧 RELATIONS+EXPERIMENTS 相同；每个
//   (id, version) 双语齐全；关系目标在解析后的版本内存在；contains 与 prerequisite
//   分别无环（DFS）；每个版本恰好一个 prerequisite 根且全部概念沿 prerequisite
//   连通到它（首路径连通性）；实验 CONCEPT 与概念 EXPERIMENTS 双向一致、双语
//   齐全、形状合法（步骤非空、zio 代码块存在、预期观察非空）；映射条目的来源/
//   目标在对应版本存在。任何失败收集全部错误后以非零退出。
import { mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join, relative } from 'node:path';
import { renderOrg } from '../src/lib/org-render.mjs';

const conceptsDir = fileURLToPath(new URL('../content/concepts/', import.meta.url));
const experimentsDir = fileURLToPath(new URL('../content/experiments/', import.meta.url));
const outDir = fileURLToPath(new URL('../public/data/', import.meta.url));
const outFile = join(outDir, 'concepts-graph.json');

const ID_RE = /^[a-z0-9]+(-[a-z0-9]+)*$/;
const VERSION_RE = /^v\d+$/;
const LANGS = new Set(['zh', 'en']);
const RELATION_KINDS = new Set(['contains', 'prerequisite', 'related', 'contrast']);
const OBSERVATION_RE = /^\s*(?:预期观察|Expected observation)[：:]\s*(.+)$/;
const STEP_TITLE_RE = /^(?:步骤|Step)\s*(\d+)[：:]/;

const errors = [];
const fail = (message) => errors.push(message);

// ── org 关键字解析 ──────────────────────────────────────────────────
// 注意 `+` 必须转义：`#+` 在正则里是"一个或多个 #"，org 关键字是字面量 "#+"。
function parseKeywords(source) {
  const keywords = new Map();
  for (const line of source.split('\n')) {
    const m = line.match(/^\s*#\+([A-Z_-]+):\s*(.*)$/);
    if (!m) continue;
    const [, key, value] = m;
    (keywords.get(key) ?? keywords.set(key, []).get(key)).push(value.trim());
  }
  return keywords;
}

function oneKeyword(keywords, file, key, { required = false } = {}) {
  const values = keywords.get(key);
  if (!values || values.length === 0) {
    if (required) fail(`${file}: 缺少 #+${key}: 关键字`);
    return null;
  }
  if (values.length > 1) fail(`${file}: #+${key}: 出现 ${values.length} 次，只允许一次`);
  return values[0];
}

function parseRelations(raw, file) {
  if (!raw) return [];
  const relations = [];
  for (const item of raw.split(',')) {
    const text = item.trim();
    if (!text) continue;
    const m = text.match(/^(contains|prerequisite|related|contrast)\s*:\s*([^\s]+)$/);
    if (!m) {
      fail(`${file}: 非法关系条目 "${text}"（形状必须是 kind: target，kind ∈ contains|prerequisite|related|contrast）`);
      continue;
    }
    const [, kind, target] = m;
    if (!ID_RE.test(target)) {
      fail(`${file}: 关系目标 "${target}" 不是 kebab-case 概念 ID`);
      continue;
    }
    relations.push({ kind, target });
  }
  return relations;
}

function parseIdList(raw, file, key) {
  if (!raw) return [];
  const ids = [];
  for (const item of raw.split(',')) {
    const id = item.trim();
    if (!id) continue;
    if (!ID_RE.test(id)) fail(`${file}: #+${key} 条目 "${id}" 不是 kebab-case ID`);
    else ids.push(id);
  }
  return ids;
}

function walkOrg(dir, out = []) {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return out;
  }
  for (const entry of entries) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) walkOrg(full, out);
    else if (entry.name.endsWith('.org')) out.push(full);
  }
  return out;
}

// ── 概念文件 ────────────────────────────────────────────────────────
const conceptFiles = []; // { id, version, lang, title, revision, relations, experiments, html, file }
const mappingFile = [];

for (const file of walkOrg(conceptsDir).sort()) {
  const rel = relative(conceptsDir, file).split('\\').join('/');
  const source = readFileSync(file, 'utf8');
  if (rel === 'version-maps.org') {
    mappingFile.push({ file, source });
    continue;
  }
  const m = rel.match(/^(v\d+)\/(zh|en)\/([a-z0-9-]+)\.org$/);
  if (!m) {
    fail(`concepts/${rel}: 路径必须是 <version>/<lang>/<id>.org（version 形如 v1，lang 为 zh|en）`);
    continue;
  }
  const [, dirVersion, dirLang, stem] = m;
  const keywords = parseKeywords(source);
  const where = `concepts/${rel}`;

  const docFormat = oneKeyword(keywords, where, 'DOC_FORMAT', { required: true });
  if (docFormat !== 'org') fail(`${where}: #+DOC_FORMAT: 必须是 org（ADR-047 默认 Org），得到 "${docFormat}"`);
  const id = oneKeyword(keywords, where, 'ID', { required: true });
  if (id !== stem) fail(`${where}: #+ID "${id}" 与文件名 "${stem}" 不一致`);
  const version = oneKeyword(keywords, where, 'VERSION', { required: true });
  if (version !== dirVersion) fail(`${where}: #+VERSION "${version}" 与目录版本 "${dirVersion}" 不一致`);
  const lang = oneKeyword(keywords, where, 'LANG', { required: true });
  if (lang !== dirLang) fail(`${where}: #+LANG "${lang}" 与目录语言 "${dirLang}" 不一致`);
  const title = oneKeyword(keywords, where, 'TITLE', { required: true });
  const revisionRaw = oneKeyword(keywords, where, 'REVISION', { required: true });
  const revision = Number(revisionRaw);
  if (!Number.isInteger(revision) || revision < 1) fail(`${where}: #+REVISION "${revisionRaw}" 必须是 ≥1 的整数`);
  const relations = parseRelations(oneKeyword(keywords, where, 'RELATIONS'), where);
  const experiments = parseIdList(oneKeyword(keywords, where, 'EXPERIMENTS'), where, 'EXPERIMENTS');
  if (id && !ID_RE.test(id)) fail(`${where}: #+ID "${id}" 不是 kebab-case`);
  if (version && !VERSION_RE.test(version)) fail(`${where}: #+VERSION "${version}" 必须形如 v1`);
  if (!lang || !LANGS.has(lang)) fail(`${where}: #+LANG 必须是 zh|en，得到 "${lang}"`);

  conceptFiles.push({
    id, version, lang, title, revision, relations, experiments,
    html: renderOrg(source, { filePath: file }).html,
    file: where,
  });
}

// ── 概念注册表检查：唯一性、翻译一致、双语齐全 ──────────────────────
const byKey = new Map(); // `${version}\u0000${lang}\u0000${id}` → entry
for (const entry of conceptFiles) {
  const key = `${entry.version}\u0000${entry.lang}\u0000${entry.id}`;
  if (byKey.has(key)) fail(`${entry.file}: 概念 ${entry.id} 在 ${entry.version}/${entry.lang} 重复（另一个定义在 ${byKey.get(key).file}）`);
  else byKey.set(key, entry);
}
const versionsOfId = new Map(); // id → Set(version)
for (const entry of conceptFiles) {
  const set = versionsOfId.get(entry.id) ?? versionsOfId.set(entry.id, new Set()).get(entry.id);
  set.add(entry.version);
}
const ids = [...versionsOfId.keys()].sort();
for (const id of ids) {
  for (const version of versionsOfId.get(id)) {
    const zh = byKey.get(`${version}\u0000zh\u0000${id}`);
    const en = byKey.get(`${version}\u0000en\u0000${id}`);
    if (!zh || !en) {
      fail(`概念 ${id}@${version}: 翻译必须双语齐全（zh${zh ? '有' : '缺'}，en${en ? '有' : '缺'}）`);
      continue;
    }
    const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
    if (!same(zh.relations, en.relations)) {
      fail(`概念 ${id}@${version}: 翻译共享结构——zh 与 en 的 #+RELATIONS 必须一致`);
    }
    if (!same(zh.experiments, en.experiments)) {
      fail(`概念 ${id}@${version}: 翻译共享结构——zh 与 en 的 #+EXPERIMENTS 必须一致`);
    }
  }
}

// ── 版本解析：目标版本概念集 = 该版本文件 ∪ 未被改写的低版本文件 ────
const versionNumbers = (v) => Number(v.slice(1));
const allVersions = [...new Set(conceptFiles.map((e) => e.version))].sort((a, b) => versionNumbers(a) - versionNumbers(b));
function resolvedVersionOf(id, target) {
  const available = [...versionsOfId.get(id)].sort((a, b) => versionNumbers(a) - versionNumbers(b));
  let resolved = null;
  for (const version of available) {
    if (versionNumbers(version) <= versionNumbers(target)) resolved = version;
  }
  return resolved;
}
function resolvedSet(target) {
  const set = new Map(); // id → entry（zh 侧，关系双语一致）
  for (const id of ids) {
    const version = resolvedVersionOf(id, target);
    if (version) set.set(id, byKey.get(`${version}\u0000zh\u0000${id}`));
  }
  return set;
}

// 结构校验：悬空目标、contains/prerequisite 无环（DFS）、唯一 prerequisite 根
function dfsCycle(adjacency, label, target) {
  const state = new Map(); // 0=未访问 1=在栈 2=完成
  const stack = [];
  function visit(id) {
    state.set(id, 1);
    stack.push(id);
    for (const next of adjacency.get(id) ?? []) {
      const s = state.get(next) ?? 0;
      if (s === 1) {
        const cycle = [...stack.slice(stack.indexOf(next)), next].join(' → ');
        fail(`${target}: ${label} 关系存在环：${cycle}`);
        return true;
      }
      if (s === 0 && visit(next)) return true;
    }
    stack.pop();
    state.set(id, 2);
    return false;
  }
  for (const id of [...adjacency.keys()].sort()) {
    if ((state.get(id) ?? 0) === 0 && visit(id)) return;
  }
}

const graphEdges = {}; // version → [{ from, to, kind }]
for (const version of allVersions) {
  const set = resolvedSet(version);
  const adjacency = new Map(); // kind → id → [targets]
  const relationOf = new Map(); // id → relations
  for (const [id, entry] of set) {
    relationOf.set(id, entry.relations);
    for (const { kind, target } of entry.relations) {
      if (!set.has(target)) {
        fail(`${version}: 概念 ${id} 的 ${kind} 目标 "${target}" 在该版本解析后的概念集中不存在`);
        continue;
      }
      const inner = adjacency.get(kind) ?? adjacency.set(kind, new Map()).get(kind);
      (inner.get(id) ?? inner.set(id, []).get(id)).push(target);
    }
  }
  for (const kind of ['contains', 'prerequisite']) {
    dfsCycle(adjacency.get(kind) ?? new Map(), kind, version);
  }
  const prerequisite = adjacency.get('prerequisite') ?? new Map();
  const roots = [...set.keys()].filter((id) => (prerequisite.get(id) ?? []).length === 0).sort();
  if (roots.length !== 1) {
    fail(`${version}: 首路径连通性要求恰好一个 prerequisite 根（无 prerequisite 出边的概念），找到 ${roots.length} 个：${roots.join(', ') || '(无)'}`);
  }
  // 每个概念沿 prerequisite 连通到根（环已单独拒绝，这里显式走一遍给可读错误）
  if (roots.length === 1) {
    const [root] = roots;
    for (const id of [...set.keys()].sort()) {
      const seen = new Set();
      let cursor = id;
      while (cursor !== root) {
        if (seen.has(cursor)) break; // 环已由 DFS 检测报告
        seen.add(cursor);
        const next = (prerequisite.get(cursor) ?? [])[0];
        if (!next) break;
        cursor = next;
      }
      if (cursor !== root) fail(`${version}: 概念 ${id} 沿 prerequisite 无法连通到根 ${root}`);
    }
  }
  graphEdges[version] = [];
  for (const [id, relations] of [...relationOf].sort(([a], [b]) => a.localeCompare(b))) {
    for (const { kind, target } of relations) {
      graphEdges[version].push({ from: id, to: target, kind });
    }
  }
  graphEdges[version].sort((a, b) => a.kind.localeCompare(b.kind) || a.from.localeCompare(b.from) || a.to.localeCompare(b.to));
}

// ── 实验文件 ────────────────────────────────────────────────────────
const experiments = [];
for (const file of walkOrg(experimentsDir).sort()) {
  const rel = relative(experimentsDir, file).split('\\').join('/');
  const m = rel.match(/^(zh|en)\/([a-z0-9-]+)\.org$/);
  if (!m) {
    fail(`experiments/${rel}: 路径必须是 <lang>/<id>.org（lang 为 zh|en）`);
    continue;
  }
  const [, dirLang, stem] = m;
  const source = readFileSync(file, 'utf8');
  const keywords = parseKeywords(source);
  const where = `experiments/${rel}`;

  const docFormat = oneKeyword(keywords, where, 'DOC_FORMAT', { required: true });
  if (docFormat !== 'org') fail(`${where}: #+DOC_FORMAT: 必须是 org，得到 "${docFormat}"`);
  const id = oneKeyword(keywords, where, 'ID', { required: true });
  if (id !== stem) fail(`${where}: #+ID "${id}" 与文件名 "${stem}" 不一致`);
  const lang = oneKeyword(keywords, where, 'LANG', { required: true });
  if (lang !== dirLang) fail(`${where}: #+LANG "${lang}" 与目录语言 "${dirLang}" 不一致`);
  const title = oneKeyword(keywords, where, 'TITLE', { required: true });
  const concept = oneKeyword(keywords, where, 'CONCEPT', { required: true });
  const reset = oneKeyword(keywords, where, 'RESET', { required: true });
  const initEnv = oneKeyword(keywords, where, 'INIT_ENV', { required: true });
  if (!reset) fail(`${where}: #+RESET 重置语义说明不得为空`);
  if (!initEnv) fail(`${where}: #+INIT_ENV 初始环境来源声明不得为空`);

  // 步骤形状：`** 步骤 N：`／`** Step N:` 节，编号连续；每步含 zio 代码块与非空预期观察
  const sections = [];
  for (const line of source.split('\n')) {
    const heading = line.match(/^\*\*\s+(.+)$/);
    if (heading) sections.push({ title: heading[1].trim(), lines: [] });
    else if (sections.length) sections[sections.length - 1].lines.push(line);
  }
  const steps = [];
  let expectedNumber = 1;
  for (const section of sections) {
    const mStep = section.title.match(STEP_TITLE_RE);
    if (!mStep) {
      fail(`${where}: 二级标题 "${section.title}" 不是步骤节（应为 "步骤 N：…" 或 "Step N: …"）`);
      continue;
    }
    const number = Number(mStep[1]);
    if (number !== expectedNumber) {
      fail(`${where}: 步骤编号应为 ${expectedNumber}，得到 ${number}（步骤必须从 1 连续编号）`);
    }
    expectedNumber = number + 1;
    const text = section.lines.join('\n');
    const codeBlocks = [...text.matchAll(/^#\+BEGIN_SRC zio\s*$(.*?)^#\+END_SRC\s*$/gms)]
      .map((mCode) => mCode[1].trim())
      .filter(Boolean);
    if (codeBlocks.length === 0) fail(`${where}: ${section.title}——步骤必须包含至少一个非空 #+BEGIN_SRC zio 代码块`);
    const observation = text.split('\n').map((line) => line.match(OBSERVATION_RE)?.[1]).find(Boolean);
    if (!observation || !observation.trim()) {
      fail(`${where}: ${section.title}——步骤必须有一行非空的「预期观察：」/「Expected observation:」`);
    }
    steps.push({ title: section.title, codeBlocks: codeBlocks.length, observation: observation?.trim() ?? '' });
  }
  if (steps.length === 0) fail(`${where}: 实验必须包含至少一个步骤节（"** 步骤 1：…"）`);

  experiments.push({
    id, lang, title, concept, reset, initEnv, steps,
    html: renderOrg(source, { filePath: file }).html,
    file: where,
  });
}

// 实验唯一性、双语齐全、CONCEPT 双向一致
const expByKey = new Map();
for (const entry of experiments) {
  const key = `${entry.lang}\u0000${entry.id}`;
  if (expByKey.has(key)) fail(`${entry.file}: 实验 ${entry.id} 在 ${entry.lang} 重复`);
  else expByKey.set(key, entry);
}
const expIds = [...new Set(experiments.map((e) => e.id))].sort();
for (const id of expIds) {
  if (!expByKey.has(`zh\u0000${id}`) || !expByKey.has(`en\u0000${id}`)) {
    fail(`实验 ${id}: 必须双语齐全（zh${expByKey.has(`zh\u0000${id}`) ? '有' : '缺'}，en${expByKey.has(`en\u0000${id}`) ? '有' : '缺'}）`);
  }
}
const conceptIdSet = new Set(ids);
for (const entry of experiments) {
  if (!conceptIdSet.has(entry.concept)) {
    fail(`${entry.file}: #+CONCEPT "${entry.concept}" 不是已声明的概念 ID`);
    continue;
  }
  const attached = new Set(
    conceptFiles.filter((c) => c.id === entry.concept).flatMap((c) => c.experiments),
  );
  if (!attached.has(entry.id)) {
    fail(`${entry.file}: 实验 ${entry.id} 声明概念 ${entry.concept}，但该概念的 #+EXPERIMENTS 未回指（双向一致）`);
  }
}
for (const entry of conceptFiles) {
  for (const expId of entry.experiments) {
    if (!expIds.includes(expId)) {
      fail(`${entry.file}: #+EXPERIMENTS 引用的实验 "${expId}" 不存在`);
    }
  }
}

// ── 版本映射条目 ────────────────────────────────────────────────────
const mappings = [];
for (const { file, source } of mappingFile) {
  const keywords = parseKeywords(source);
  const from = oneKeyword(keywords, 'concepts/version-maps.org', 'MAP_FROM', { required: true });
  const to = oneKeyword(keywords, 'concepts/version-maps.org', 'MAP_TO', { required: true });
  if (!from || !to) continue;
  if (!allVersions.includes(from)) fail(`version-maps.org: #+MAP_FROM "${from}" 不是已声明版本`);
  if (!allVersions.includes(to)) fail(`version-maps.org: #+MAP_TO "${to}" 不是已声明版本`);
  for (const raw of keywords.get('MAP') ?? []) {
    const m = raw.match(/^(rename|split|delete)\s+([a-z0-9-]+)\s*->\s*(.+)$/);
    if (!m) {
      fail(`version-maps.org: 非法映射条目 "${raw}"（形状：kind source -> targets，kind ∈ rename|split|delete）`);
      continue;
    }
    const [, kind, sourceId, targetsRaw] = m;
    const targets = targetsRaw.trim() === 'nil' ? [] : targetsRaw.split(',').map((t) => t.trim()).filter(Boolean);
    const fromSet = allVersions.includes(from) ? resolvedSet(from) : new Map();
    const toSet = allVersions.includes(to) ? resolvedSet(to) : new Map();
    const exists = (set, id) => `${set.has(id) ? '有' : '缺'}`;
    if (!fromSet.has(sourceId)) {
      fail(`version-maps.org: 映射来源 "${sourceId}" 在 ${from} 版本不存在`);
    }
    if (kind === 'rename' || kind === 'delete') {
      if (toSet.has(sourceId)) fail(`version-maps.org: ${kind} 映射要求来源 "${sourceId}" 在 ${to} 版本已不存在（当前${exists(toSet, sourceId)}）`);
    } else if (kind === 'split' && !toSet.has(sourceId)) {
      fail(`version-maps.org: split 映射要求来源 "${sourceId}" 在 ${to} 版本仍存在（当前${exists(toSet, sourceId)}）`);
    }
    if (kind === 'delete' && targets.length > 0) {
      fail(`version-maps.org: delete 映射的目标必须是 nil`);
    } else if (kind !== 'delete' && targets.length === 0) {
      fail(`version-maps.org: ${kind} 映射必须给出至少一个目标概念 ID`);
    }
    for (const target of targets) {
      if (!toSet.has(target)) fail(`version-maps.org: 映射目标 "${target}" 在 ${to} 版本不存在`);
    }
    mappings.push({ kind, source: sourceId, targets, from, to });
  }
}

// ── 输出 ────────────────────────────────────────────────────────────
if (errors.length > 0) {
  for (const message of errors) console.error(`concepts graph: ✗ ${message}`);
  console.error(`concepts graph: ${errors.length} 个校验错误，构建失败`);
  process.exit(1);
}

const catalog = Object.fromEntries(
  allVersions.map((version) => {
    const set = resolvedSet(version);
    const roots = [...set.keys()].filter((id) => !(set.get(id).relations.some((r) => r.kind === 'prerequisite')));
    return [version, { concepts: set.size, root: roots[0] ?? null }];
  }),
);

mkdirSync(outDir, { recursive: true });
writeFileSync(outFile, JSON.stringify({
  schema: 1,
  versions: allVersions,
  languages: [...LANGS].sort(),
  catalog,
  concepts: conceptFiles
    .sort((a, b) => a.id.localeCompare(b.id) || versionNumbers(a.version) - versionNumbers(b.version) || a.lang.localeCompare(b.lang))
    .map(({ id, version, lang, title, revision, relations, experiments: attached, html }) => ({
      id, version, lang, title, revision, relations, experiments: attached, html,
    })),
  graphs: graphEdges,
  experiments: experiments
    .sort((a, b) => a.id.localeCompare(b.id) || a.lang.localeCompare(b.lang))
    .map(({ id, lang, title, concept, reset, initEnv, steps, html }) => ({
      id, lang, title, concept, reset, initEnv, steps, html,
    })),
  mappings,
}, null, 2) + '\n');

const conceptCount = ids.length;
const fileCount = conceptFiles.length;
const edgeCounts = allVersions.map((v) => `${v}: ${graphEdges[v].length}`).join(', ');
console.log(`concepts graph: ${conceptCount} concepts (${fileCount} files), edges ${edgeCounts}, ${expIds.length} experiments, ${mappings.length} mappings`);
