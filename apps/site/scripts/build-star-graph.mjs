// build-star-graph.mjs — 星图节点/关系数据（site-star-map.org 的图模型）。
//
// 节点 = 发行产物、模块、文档页、概念、实验与应用；关系 = 内容模型中可
// 查询的包含（contains）、前置（prerequisite）、相关（related）与对照
// （contrast）。数据源：site-content.json（页面族 + api/tools 模块）与
// concepts-graph.json（概念 + 图边 + 实验）——节点面板和 SSR 导航从这同
// 一份产物产生（设计 §节点、关系和展示状态）。
//
// 切片一范围：六个一级星球 + 二级节点；函数符号不单独成节点（模块页正文
// 已列出，右侧邻接按模块给出）。版本固定 v1/zh（切片三接真实发行）。
//
// 校验 fail-closed：星图内每条边必须落在已知节点；每个节点必须有路由、
// 标题；路由不得重复。星球节点与族落点页同址（/intro/、/tutorial/）——
// 星球节点收编落点页，中央面板直接渲染该页正文。

import { readFileSync, writeFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const siteRoot = fileURLToPath(new URL('../', import.meta.url));
const outPath = join(siteRoot, 'public', 'data', 'star-graph.json');

const site = JSON.parse(readFileSync(join(siteRoot, 'public', 'data', 'site-content.json'), 'utf8'));
const cg = JSON.parse(readFileSync(join(siteRoot, 'public', 'data', 'concepts-graph.json'), 'utf8'));

const failures = [];
const fail = (msg) => failures.push(msg);

// ── 六个一级星球（site-star-map.org §六个入口与中央面板） ─────────────
const MODULES = [
  { id: 'lang-intro', title: '语言介绍', route: '/intro/', summary: 'Zio 的语言定位、特点和一个短的首例。' },
  { id: 'manual', title: '手册', route: '/tutorial/', summary: '按编程任务组织的教程、语法和库参考。' },
  { id: 'function-map', title: '函数地图', route: '/reference/', summary: '可检索的定义、模块和分类关系。' },
  { id: 'concepts', title: '构想', route: '/v/v1/zh/concepts/', summary: '语言规则、设计动机、原理与取舍，以及对应的实测用例。' },
  { id: 'repl', title: '交互空间', route: '/playground/', summary: '编辑器、项目文件与真实运行环境。' },
  { id: 'apps', title: '应用', route: '/blocks/', summary: '积木工坊、SICP 课程与可独立打开的应用。' },
];

// 星球节点与族落点页同址：该族的 index 页不再单设节点。
const ABSORBED_LANDINGS = new Set(['intro', 'tutorial']);

const nodes = {};
const edges = [];
const seenRoutes = new Set();

function addNode(node) {
  if (Object.hasOwn(nodes, node.id)) {
    fail(`星图节点 id 重复：${node.id}`);
    return;
  }
  if (!node.route || !node.title) {
    fail(`星图节点缺路由或标题：${node.id}`);
    return;
  }
  const routeKey = node.route.replace(/\/$/, '') || '/';
  if (seenRoutes.has(routeKey)) {
    fail(`星图路由重复：${node.route}（${node.id}）`);
    return;
  }
  seenRoutes.add(routeKey);
  nodes[node.id] = {
    kind: 'page',
    module: null,
    summary: '',
    children: [],
    prereq: [],
    related: [],
    contrast: [],
    ...node,
  };
}

// ── 页面节点（路由与 site--dispatch 的段位规则一致） ──────────────────
function pageRoute(id, family) {
  if (id === family) return `/${family}/`;
  return `/${id}/`;
}

function stripHtml(html) {
  return html
    .replace(/<[^>]+>/g, ' ')
    .replace(/&[a-z]+;/gi, ' ')
    .replace(/\s+/g, ' ')
    .trim();
}

function summaryOf(html, fallback = '') {
  const text = stripHtml(html ?? '');
  return text.length > 96 ? `${text.slice(0, 96)}…` : text || fallback;
}

// Phase A — 全部节点先落位（星球 → 族页 → 概念/实验 → 模块 → 附属页）。
for (const m of MODULES) {
  addNode({ id: m.id, kind: 'module', module: m.id, title: m.title, summary: m.summary, route: m.route });
}

for (const [family, meta] of Object.entries(site.families)) {
  for (const id of meta.order) {
    if (ABSORBED_LANDINGS.has(id)) continue;
    const page = site.pages[id];
    addNode({
      id,
      kind: 'page',
      title: page.title,
      summary: summaryOf(page.html, page.description),
      route: pageRoute(id, family),
    });
  }
}

// 族 → 星球归属（决定左图定位与「所属星球」）。
const FAMILY_MODULE = {
  intro: 'lang-intro',
  tutorial: 'manual',
  syntax: 'manual',
  libraries: 'manual',
  'cl-compat': 'manual',
  concepts: 'concepts',
  map: 'concepts',
  'sicp-guide': 'apps',
  contribute: 'apps',
};
for (const [family, moduleId] of Object.entries(FAMILY_MODULE)) {
  for (const id of site.families[family]?.order ?? []) {
    if (nodes[id]) nodes[id].module = moduleId;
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

// 构想：概念节点（v1/zh）。
const conceptRoute = (id) => `/v/v1/zh/concepts/${id}/`;
const zhConcepts = cg.concepts.filter((c) => c.version === 'v1' && c.lang === 'zh');
for (const c of zhConcepts) {
  addNode({
    id: `concept/${c.id}`,
    kind: 'concept',
    module: 'concepts',
    title: c.title,
    summary: summaryOf(c.html),
    route: conceptRoute(c.id),
  });
}

// 实验（zh）——归属各自概念。
const zhExperiments = (cg.experiments ?? []).filter((e) => e.lang === 'zh');
for (const exp of zhExperiments) {
  addNode({
    id: `experiment/${exp.id}`,
    kind: 'experiment',
    module: 'repl',
    title: exp.title,
    summary: `实测实验：${exp.concept}。建立会话、执行、观察、重置。`,
    route: `/v/v1/${exp.lang}/experiments/${exp.id}/`,
  });
}

// 函数地图：函数索引 + api 模块 + 工具。
addNode({
  id: 'functions-index',
  kind: 'page',
  module: 'function-map',
  title: '函数总索引',
  summary: `${site['symbol-slugs'] ? Object.keys(site['symbol-slugs']).length : 336} 个定义的检索视图。`,
  route: '/reference/functions/',
});
for (const mod of site.api) {
  addNode({
    id: `module/${mod.id}`,
    kind: 'function',
    module: 'function-map',
    title: mod.title,
    summary: `${mod.symbolCount} 个定义 · ${mod.file}`,
    route: `/reference/${mod.id}/`,
  });
}
addNode({
  id: 'tools-index',
  kind: 'page',
  module: 'function-map',
  title: '工具总索引',
  summary: '随发行提供的命令行工具一览。',
  route: '/tools/',
});
for (const tool of site.tools) {
  addNode({
    id: `tool/${tool.id}`,
    kind: 'tool',
    module: 'function-map',
    title: tool.title,
    summary: `${tool.symbolCount} 个定义 · ${tool.file}`,
    route: `/tools/${tool.id}/`,
  });
}

// 旧路由的星图等价入口（切片一：逐项可达）。
addNode({
  id: 'roadmap-page',
  kind: 'page',
  module: 'lang-intro',
  title: '路线图',
  summary: '语言与环境的阶段规划与特性状态。',
  route: '/roadmap/',
});
addNode({
  id: 'agent-page',
  kind: 'page',
  module: 'apps',
  title: 'Agent 场景',
  summary: '把 Zio 用作 Agent 执行与探索环境的场景与入口。',
  route: '/agent/',
});
addNode({
  id: 'download-page',
  kind: 'page',
  module: 'apps',
  title: '下载',
  summary: 'CLI 与各平台发行物的获取方式。',
  route: '/download/',
});

// Phase B — 关系边（全部节点已就位）。
function contains(parent, child) {
  if (!nodes[parent] || !nodes[child]) {
    fail(`包含边悬空：${parent} → ${child}`);
    return;
  }
  if (!nodes[parent].children.includes(child)) nodes[parent].children.push(child);
  edges.push({ from: parent, to: child, kind: 'contains' });
}

// 语言介绍：welcome 在前，intro 族按序；路线图挂语言介绍。
contains('lang-intro', 'welcome');
for (const id of site.families.intro?.order ?? []) {
  if (!ABSORBED_LANDINGS.has(id)) contains('lang-intro', id);
}
contains('lang-intro', 'roadmap-page');

// 手册：教程族 + 语法 + 标准库 + CL 兼容。
for (const id of site.families.tutorial?.order ?? []) {
  if (!ABSORBED_LANDINGS.has(id)) contains('manual', id);
}
contains('manual', 'syntax');
contains('manual', 'libraries');
contains('manual', 'cl-compat');

// 函数地图：函数索引 + 全部模块 + 工具索引与工具。
contains('function-map', 'functions-index');
for (const mod of site.api) contains('function-map', `module/${mod.id}`);
contains('function-map', 'tools-index');
for (const tool of site.tools) contains('function-map', `tool/${tool.id}`);

// 语言地图（/map/ 是交互视图页，无 org 落点）——主题页挂它下面。
addNode({
  id: 'map-view',
  kind: 'page',
  module: 'concepts',
  title: '语言地图',
  summary: '语言特性的依赖全景：从读到编译到运行时的整张图。',
  route: '/map/',
});
for (const id of site.families.map?.order ?? []) {
  if (nodes[id]) contains('map-view', id);
}

// 构想：概念逐个挂入；版本对照页与语言地图。
for (const c of zhConcepts) contains('concepts', `concept/${c.id}`);
contains('concepts', 'concepts/version-maps');
contains('concepts', 'map-view');

// 交互空间：playground 是星球落点，实验经概念两跳可达；这里补
// 概念 → 实验的包含边（从概念页能沿右图进入实验）。
for (const exp of zhExperiments) {
  const conceptId = `concept/${exp.concept}`;
  if (!nodes[conceptId]) {
    fail(`实验 ${exp.id} 的概念不存在：${exp.concept}`);
    continue;
  }
  contains(conceptId, `experiment/${exp.id}`);
}

// 应用：积木工坊为落点，SICP、贡献指南、Agent、下载挂入。
contains('apps', 'sicp-guide');
contains('apps', 'contribute');
contains('apps', 'agent-page');
contains('apps', 'download-page');

// 概念图边（前置/相关/对照）——只取 v1。
for (const e of cg.graphs.v1 ?? []) {
  const from = `concept/${e.from}`;
  const to = `concept/${e.to}`;
  if (!nodes[from] || !nodes[to]) {
    fail(`概念边悬空：${e.from} → ${e.to}（${e.kind}）`);
    continue;
  }
  if (e.kind === 'prerequisite') nodes[from].prereq.push(to);
  else if (e.kind === 'related') nodes[from].related.push(to);
  else if (e.kind === 'contrast') nodes[from].contrast.push(to);
  else fail(`未知概念边类型：${e.kind}`);
  edges.push({ from, to, kind: e.kind });
}

// ── 校验汇总 ────────────────────────────────────────────────────────
for (const [id, node] of Object.entries(nodes)) {
  for (const rel of ['children', 'prereq', 'related', 'contrast']) {
    for (const to of node[rel]) {
      if (!nodes[to]) fail(`节点 ${id} 的 ${rel} 悬空：${to}`);
    }
  }
}
if (failures.length > 0) {
  console.error(`\n星图数据校验未通过（${failures.length} 项）：`);
  for (const f of failures) console.error(`- ${f}`);
  process.exit(1);
}

const doc = {
  schema: 1,
  modules: MODULES,
  nodes,
  edges,
};
writeFileSync(outPath, JSON.stringify(doc, null, 1) + '\n');
const kb = Math.round(statSync(outPath).size / 1024);
const byKind = {};
for (const n of Object.values(nodes)) byKind[n.kind] = (byKind[n.kind] ?? 0) + 1;
console.log(
  `star-graph.json: ${Object.keys(nodes).length} 节点 / ${edges.length} 边（${kb} KB）— ` +
  Object.entries(byKind).map(([k, v]) => `${k} ${v}`).join(' · '),
);
