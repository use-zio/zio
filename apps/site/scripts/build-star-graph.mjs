// build-star-graph.mjs — 星图：全站的组织模型（节点 + 有名关系）。
//
// 一张图组织全站（site-star-map.org §节点、关系和展示状态）：
//   节点 = 六个一级星球、族落点页、内容页、概念、实验、库模块与工具；
//   关系 = 包含（contains）、前置（prerequisite）、相关（related）、对照
//   （contrast）；函数不单独成节点，由页面的 #+FUNCTIONS 关联到函数页。
//
// 归属与关系来自内容本身，这里不维护映射表：
//   - 族 → 星球：族落点页（或首页）的 #+MODULE（build-site-graph.mjs 读出）；
//   - 页面关系：页面头部的 #+PREREQUISITE / #+RELATED / #+CONTRAST；
//   - 关联函数：#+FUNCTIONS，名称必须存在于 symbols.json。
// 语言地图主题页的 #+RELATED 沿用其既有约定（逗号分隔的裸主题 id）。
//
// 校验 fail-closed：每条边落在已知节点；每个节点有路由与标题；路由不重复；
// 每个节点都能从某个星球沿包含边到达（不收孤儿）；函数名必须存在。
//
// 产物（public/data/）：
//   star-graph.json     schema 2：modules / nodes{id:…} / edges[{from,to,kind}] /
//                       teaches{函数名: [页面 id…]}
//   search-index.json   图节点 + 函数定义的检索条目（顶栏搜索与 /search 共用）

import { readFileSync, writeFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const siteRoot = fileURLToPath(new URL('../', import.meta.url));
const outDir = join(siteRoot, 'public', 'data');

const site = JSON.parse(readFileSync(join(outDir, 'site-content.json'), 'utf8'));
const cg = JSON.parse(readFileSync(join(outDir, 'concepts-graph.json'), 'utf8'));
const symbols = JSON.parse(readFileSync(join(outDir, 'symbols.json'), 'utf8'));

const failures = [];
const fail = (msg) => failures.push(msg);

// ── 六个一级星球（site-star-map.org §六个入口与中央面板） ─────────────
// route 是星球的落点：语言介绍收编入门首页，函数地图落在可检索的定义页。
const MODULES = [
  { id: 'lang-intro', title: '语言介绍', route: '/intro/', summary: 'Zio 的语言定位、特点和一个短的首例。' },
  { id: 'manual', title: '手册', route: '/manual/', summary: '按编程任务组织的教程、语法和库参考。' },
  { id: 'function-map', title: '函数地图', route: '/reference/functions/', summary: '可检索的定义、模块和分类关系。' },
  { id: 'concepts', title: '构想', route: '/v/v1/zh/concepts/', summary: '语言规则、设计动机、原理与取舍，以及对应的实测用例。' },
  { id: 'repl', title: '交互空间', route: '/playground/', summary: '编辑器、项目文件与真实运行环境。' },
  { id: 'apps', title: '应用', route: '/blocks/', summary: '积木工坊、SICP 课程与可独立打开的应用。' },
];
const PLANET = new Set(MODULES.map((m) => m.id));

// 没有落点页、由 SSR 交互视图承接的族：视图页即枢纽节点。
const VIEW_HUBS = {
  map: { id: 'map-view', title: '语言地图', summary: '语言特性的依赖全景：从读到编译到运行时的整张图。', module: 'concepts' },
};

const nodes = {};
const edges = [];
const seenRoutes = new Map();

function addNode(node) {
  if (Object.hasOwn(nodes, node.id)) return fail(`星图节点 id 重复：${node.id}`);
  if (!node.route || !node.title) return fail(`星图节点缺路由或标题：${node.id}`);
  const routeKey = node.route.replace(/\/$/, '') || '/';
  if (seenRoutes.has(routeKey)) {
    return fail(`星图路由重复：${node.route}（${node.id} 与 ${seenRoutes.get(routeKey)} 同址）`);
  }
  seenRoutes.set(routeKey, node.id);
  nodes[node.id] = {
    kind: 'page',
    module: null,
    parent: null,
    summary: '',
    children: [],
    prereq: [],
    related: [],
    contrast: [],
    functions: [],
    ...node,
  };
}

// 包含边。parent 记第一个收编者（实验同时挂在概念与交互空间下）。
function contains(parent, child) {
  if (!nodes[parent] || !nodes[child]) return fail(`包含边悬空：${parent} → ${child}`);
  if (!nodes[parent].children.includes(child)) nodes[parent].children.push(child);
  if (nodes[child].parent === null && !PLANET.has(child)) nodes[child].parent = parent;
  if (!edges.some((e) => e.from === parent && e.to === child)) {
    edges.push({ from: parent, to: child, kind: 'contains' });
  }
}

// 摘要取正文的第一段文字：正文开头的标题（概念页的 <h2>概念</h2>）不算，
// 否则摘要以「概念 」起头；数字实体还原成字符，命名的其余实体按空白算。
function stripHtml(html) {
  const entity = (_, body, hex) => {
    const cp = parseInt(body, hex ? 16 : 10);
    return Number.isFinite(cp) && cp <= 0x10ffff ? String.fromCodePoint(cp) : ' ';
  };
  return html
    .replace(/<h[1-6]\b[^>]*>[\s\S]*?<\/h[1-6]>/gi, ' ')
    .replace(/<[^>]+>/g, ' ')
    .replace(/&#x([0-9a-f]+);/gi, (m, h) => entity(m, h, true))
    .replace(/&#(\d+);/g, (m, d) => entity(m, d, false))
    .replace(/&amp;/gi, '&')
    .replace(/&[a-z]+;/gi, ' ')
    .replace(/\s+/g, ' ')
    .trim();
}

function summaryOf(html, fallback = '') {
  const text = stripHtml(html ?? '');
  return text.length > 96 ? `${text.slice(0, 96)}…` : text || fallback;
}

// ── Phase A — 节点 ──────────────────────────────────────────────────
for (const m of MODULES) {
  addNode({ id: m.id, kind: 'module', module: m.id, title: m.title, summary: m.summary, route: m.route });
}

// 页面族：落点页（index.org）是枢纽，其余页面是它的子节点；星球落点与族
// 落点同址时由星球直接收编（/intro/ 既是「语言介绍」也是入门首页）。
// 落点页按 #+ORDER 进入星球（教程在语法参考之前）。
const familiesInOrder = Object.entries(site.families).sort((a, b) => {
  const orderOf = ([family, meta]) => (meta.order[0] === family ? site.pages[family].order : 1e9);
  return orderOf(a) - orderOf(b);
});
for (const [family, meta] of familiesInOrder) {
  const ids = meta.order;
  const hasLanding = ids[0] === family;
  const view = VIEW_HUBS[family];
  const planet = view?.module ?? meta.module;
  if (!PLANET.has(planet ?? '')) {
    fail(`族 ${family} 没有归属星球：落点页缺 #+MODULE（或星球 id 无效：${planet ?? '无'}）`);
    continue;
  }
  const addPageNode = (id) => {
    const page = site.pages[id];
    addNode({
      id,
      kind: 'page',
      module: planet,
      title: page.title,
      summary: page.description || summaryOf(page.html),
      route: `/${id}/`,
    });
  };

  if (view && !hasLanding) {
    addNode({ id: view.id, kind: 'page', module: planet, title: view.title, summary: view.summary, route: meta.route });
    contains(planet, view.id);
    for (const id of ids) {
      addPageNode(id);
      contains(view.id, id);
    }
  } else if (hasLanding && nodes[planet].route !== `/${family}/`) {
    addPageNode(family);
    contains(planet, family);
    for (const id of ids.slice(1)) {
      addPageNode(id);
      contains(family, id);
    }
  } else {
    for (const id of hasLanding ? ids.slice(1) : ids) {
      addPageNode(id);
      contains(planet, id);
    }
  }
}

// 旧首页的等价去向：/welcome/（scenes/features/steps 同数据）。
addNode({
  id: 'welcome',
  kind: 'page',
  module: 'lang-intro',
  title: 'Zio 是什么',
  summary: 'Lisp 家族的通用编程语言：表达式、函数、数据与宏，一句话看清定位与特点。',
  route: '/welcome/',
});
contains('lang-intro', 'welcome');

// 构想：概念节点（v1/zh）。
const conceptRoute = (id) => `/v/v1/zh/concepts/${id}/`;
const zhConcepts = cg.concepts.filter((c) => c.version === 'v1' && c.lang === 'zh');
const conceptTitle = Object.fromEntries(zhConcepts.map((c) => [c.id, c.title]));
for (const c of zhConcepts) {
  addNode({ id: `concept/${c.id}`, kind: 'concept', module: 'concepts', title: c.title, summary: summaryOf(c.html), route: conceptRoute(c.id) });
  contains('concepts', `concept/${c.id}`);
}

// 函数地图：可检索的定义页是星球落点；库与 API（模块清单）、模块与工具是子节点。
// 模块标题是源码首行注释（常是长句）——label 取源码路径作短名，结构树与
// 关系列表用短名，完整标题留给页面与检索。
addNode({
  id: 'reference-index',
  kind: 'page',
  module: 'function-map',
  title: '库与 API',
  summary: `${site.api.length} 个模块的参考，由源码注释在构建期提取。`,
  route: '/reference/',
});
contains('function-map', 'reference-index');
for (const mod of site.api) {
  addNode({
    id: `module/${mod.id}`,
    kind: 'function',
    module: 'function-map',
    title: mod.title,
    label: mod.file.replace(/\.zio$/, ''),
    summary: `${mod.symbolCount} 个定义 · ${mod.title}`,
    route: `/reference/${mod.id}/`,
  });
  contains('function-map', `module/${mod.id}`);
}
addNode({
  id: 'tools-index',
  kind: 'page',
  module: 'function-map',
  title: '工具',
  summary: '随发行提供的命令行工具一览。',
  route: '/tools/',
});
contains('function-map', 'tools-index');
for (const tool of site.tools) {
  addNode({
    id: `tool/${tool.id}`,
    kind: 'tool',
    module: 'function-map',
    title: tool.title,
    summary: `${tool.symbolCount} 个定义 · ${tool.file}`,
    route: `/tools/${tool.id}/`,
  });
  contains('function-map', `tool/${tool.id}`);
}

// 实验（zh）：所属概念的实测用例，挂在概念下（site-star-map.org：「构想」
// = 规则、动机、取舍「以及对应的实测用例」）。交互空间的落点是在线运行页
// 本身，不再重复收编实验——一个节点只有一个上级，结构树/面包屑/翻页
// 才只有一种读法。
const zhExperiments = (cg.experiments ?? []).filter((e) => e.lang === 'zh');
for (const exp of zhExperiments) {
  addNode({
    id: `experiment/${exp.id}`,
    kind: 'experiment',
    module: 'concepts',
    title: exp.title,
    summary: `实测实验：${conceptTitle[exp.concept] ?? exp.concept}。建立会话、执行、观察、重置。`,
    route: `/v/v1/${exp.lang}/experiments/${exp.id}/`,
  });
}
for (const exp of zhExperiments) {
  const conceptId = `concept/${exp.concept}`;
  if (!nodes[conceptId]) {
    fail(`实验 ${exp.id} 的概念不存在：${exp.concept}`);
    continue;
  }
  contains(conceptId, `experiment/${exp.id}`);
}

// 旧路由与核心功能页的星图入口（逐项可达）。
addNode({ id: 'roadmap-page', kind: 'page', module: 'lang-intro', title: '特性地图与进度', summary: '按落地页结构精简的核心特性地图、ADR 定案与真实实现进度。', route: '/roadmap/' });
contains('lang-intro', 'roadmap-page');
addNode({ id: 'benchmark-page', kind: 'page', module: 'lang-intro', title: '性能基准', summary: 'Release 实测执行性能：跨语言冷进程对照、热 VM 分项与续体捕获成本。', route: '/benchmarks/' });
contains('lang-intro', 'benchmark-page');
addNode({ id: 'agent-page', kind: 'page', module: 'apps', title: 'Agent 场景', summary: '把 Zio 用作 Agent 执行与探索环境的场景与入口。', route: '/agent/' });
contains('apps', 'agent-page');
addNode({ id: 'download-page', kind: 'page', module: 'apps', title: '下载', summary: 'CLI 与各平台发行物的获取方式。', route: '/download/' });
contains('apps', 'download-page');

// ── Phase B — 关系边（全部节点已就位） ───────────────────────────────
// 概念图边（前置/相关/对照）——只取 v1。
for (const e of cg.graphs.v1 ?? []) {
  const from = `concept/${e.from}`;
  const to = `concept/${e.to}`;
  if (!nodes[from] || !nodes[to]) {
    fail(`概念边悬空：${e.from} → ${e.to}（${e.kind}）`);
    continue;
  }
  if (!['prerequisite', 'related', 'contrast'].includes(e.kind)) {
    fail(`未知概念边类型：${e.kind}`);
    continue;
  }
  const field = e.kind === 'prerequisite' ? 'prereq' : e.kind;
  if (!nodes[from][field].includes(to)) nodes[from][field].push(to);
  edges.push({ from, to, kind: e.kind });
}

// 页面在头部声明的关系与关联函数。teaches = 函数名 → 讲解它的页面
//（按声明顺序）：函数页右栏的「讲解页面」从这里读，SSR 不反向扫描。
const symbolNames = new Set(Object.keys(site['symbol-slugs'] ?? {}));
const teaches = {};
function resolveTarget(family, raw) {
  if (nodes[raw]) return raw;
  // 语言地图主题页的既有约定：裸主题 id。
  return family === 'map' && nodes[`map/${raw}`] ? `map/${raw}` : null;
}
const RELATION_FIELDS = [
  ['prerequisite', 'prereq'],
  ['related', 'related'],
  ['contrast', 'contrast'],
];
for (const [id, page] of Object.entries(site.pages)) {
  const declared = page.graph;
  if (!declared || !nodes[id]) continue;
  for (const name of declared.functions) {
    if (!symbolNames.has(name)) fail(`页面 ${id} 的 #+FUNCTIONS 引用了不存在的定义：${name}`);
  }
  nodes[id].functions = declared.functions.filter((name) => symbolNames.has(name));
  for (const name of nodes[id].functions) (teaches[name] ??= []).push(id);
  for (const [header, field] of RELATION_FIELDS) {
    for (const raw of declared[header]) {
      const to = resolveTarget(page.family, raw);
      if (!to) {
        fail(`页面 ${id} 的 #+${header.toUpperCase()} 悬空：${raw}`);
        continue;
      }
      if (!nodes[id][field].includes(to)) nodes[id][field].push(to);
      edges.push({ from: id, to, kind: header });
    }
  }
}

// ── 校验汇总 ────────────────────────────────────────────────────────
for (const [id, node] of Object.entries(nodes)) {
  for (const rel of ['children', 'prereq', 'related', 'contrast']) {
    for (const to of node[rel]) {
      if (!nodes[to]) fail(`节点 ${id} 的 ${rel} 悬空：${to}`);
    }
  }
}
// 包含链：必须无环地收束到一个星球，且该星球就是节点声明的 module——
// 服务端的结构树、面包屑与顶栏高亮都按这条链读，两种读法不能分叉。
for (const [id, node] of Object.entries(nodes)) {
  const seen = new Set([id]);
  let cur = node;
  while (cur.parent !== null) {
    if (seen.has(cur.parent)) {
      fail(`包含链成环：${id}`);
      break;
    }
    seen.add(cur.parent);
    cur = nodes[cur.parent];
    if (!cur) break; // 悬空的上级已由上面的邻接校验报过
  }
  if (cur && cur.parent === null && cur.id !== node.module) {
    fail(`节点 ${id} 的包含链收束到星球 ${cur.id}，与声明的星球 ${node.module} 不一致`);
  }
}
// 孤儿：沿包含边从全部星球出发，走不到的节点即失败。
{
  const reached = new Set(MODULES.map((m) => m.id));
  const queue = [...reached];
  while (queue.length > 0) {
    const next = nodes[queue.shift()];
    for (const child of next?.children ?? []) {
      if (!reached.has(child)) {
        reached.add(child);
        queue.push(child);
      }
    }
  }
  for (const id of Object.keys(nodes)) {
    if (!reached.has(id)) fail(`孤儿节点（无法从任何星球到达）：${id}`);
  }
}
if (failures.length > 0) {
  console.error(`\n星图数据校验未通过（${failures.length} 项）：`);
  for (const f of failures) console.error(`- ${f}`);
  process.exit(1);
}

// ── 产物 ────────────────────────────────────────────────────────────
const starPath = join(outDir, 'star-graph.json');
writeFileSync(starPath, JSON.stringify({ schema: 2, modules: MODULES, nodes, edges, teaches }, null, 1) + '\n');

// 检索条目：图节点 + 函数定义（定义不在图里成节点，但搜索要能直接到达）。
// kind 用可直接展示的种类名：库模块节点在图里是 function 种，这里写成
// module；定义则带自己的真实种类（函数/宏/native/特殊形式）。keywords =
// 页面讲解的函数名——搜 reduce 要能找到讲 reduce 的那一章。
const search = [
  ...Object.values(nodes)
    .filter((n) => n.kind !== 'module')
    .map((n) => ({
      id: n.id,
      title: n.title,
      summary: n.summary,
      kind: n.id.startsWith('module/') ? 'module' : n.kind,
      module: n.module,
      route: n.route,
      ...(n.functions.length > 0 ? { keywords: n.functions.join(' ') } : {}),
    })),
  ...symbols.map((s) => ({
    id: `fn/${s.name}`,
    title: s.name,
    summary: [s.module, s.doc].filter(Boolean).join(' · ').slice(0, 160),
    kind: s.kind,
    module: 'function-map',
    route: `/reference/functions/${site['symbol-slugs'][s.name]}/`,
  })),
];
const searchPath = join(outDir, 'search-index.json');
writeFileSync(searchPath, JSON.stringify({ schema: 1, entries: search }) + '\n');

const byKind = {};
for (const n of Object.values(nodes)) byKind[n.kind] = (byKind[n.kind] ?? 0) + 1;
const byEdge = {};
for (const e of edges) byEdge[e.kind] = (byEdge[e.kind] ?? 0) + 1;
console.log(
  `star-graph.json: ${Object.keys(nodes).length} 节点 / ${edges.length} 边（${Math.round(statSync(starPath).size / 1024)} KB）— ` +
    Object.entries(byKind).map(([k, v]) => `${k} ${v}`).join(' · ') +
    '；边 ' + Object.entries(byEdge).map(([k, v]) => `${k} ${v}`).join(' · '),
);
console.log(`search-index.json: ${search.length} 条（${Math.round(statSync(searchPath).size / 1024)} KB）`);
