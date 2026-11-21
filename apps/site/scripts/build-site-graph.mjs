// build-site-graph.mjs — 站点内容图：docs 语料（org）+ 结构化页面数据 → site-content.json
//
// zioge SSR 重写的内容管线（ADR-048 §6：构建期工具链保留，请求期不依赖
// Node/Astro）。org → HTML 的 uniorg 管线原样复用（org-render.mjs）；库与
// 工具的 `;;` doc 注释沿用 zio-lib-docs 的解析，markdown 体经 marked 渲染
// （代码围栏带 .astro-code 类，客户端 doc-rich.js 挂钩不变）。
//
// 产物 public/data/site-content.json 由 apps/server/site.zio 在启动期加载：
//   schema 1:
//     pages     {id: {family,title,description,order,html,headings,children?}}
//     families  {key: {title,route,order:[id…]}}      —— 族目录（hub/上一页下一页）
//     home      {scenes,features,steps}
//     roadmap   {statuses,environments,features,stages}
//     agent     {scenarios,cards}
//     api       [模块…]（libs/ + 内嵌 std，zio-lib-docs 同形状 + html）
//     tools     [工具…]（tools/zio，同上）
//
// 校验 fail-closed（构建期失败即退出，与 build-concepts-graph.mjs 同纪律）：
//   - 页面 id 唯一、html/title 非空；
//   - 正文里的站内链接必须落在已知路由面（页面 id、版本化 concepts、
//     API 族前缀）——悬空内链即构建失败，不发布 404。

import { readFileSync, writeFileSync, readdirSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { marked } from 'marked';
import { renderOrg, slugOf } from '../src/lib/org-render.mjs';
import { parseZioDoc } from '../src/lib/zio-lib-docs.mjs';
import { scenes, features, steps } from '../src/data/home.mjs';
import { featureStatuses, featureEnvironments, roadmapFeatures, roadmapStages } from '../src/data/roadmap.mjs';
import { scenarios } from '../src/data/agent.mjs';
import { slugTable } from '../src/lib/symbol-slug.mjs';

const siteRoot = fileURLToPath(new URL('../', import.meta.url));
const repoRoot = fileURLToPath(new URL('../../../', import.meta.url));
const contentRoot = join(siteRoot, 'content');
const outPath = join(siteRoot, 'public', 'data', 'site-content.json');

const failures = [];
const fail = (msg) => failures.push(msg);

// ── 页面族声明 ──────────────────────────────────────────────────────
// 单文件族：content/<file>.org → id 即族名；目录族：content/<dir>/**.org →
// id "<dir>/<name>"（index.org → 裸族名，即族落点页）。concepts/ 只有
// version-maps 一个页面走站点路由（其余归 concepts-graph 双发行面）。
const SINGLE_FILE_FAMILIES = ['syntax', 'tutorial', 'libraries', 'sicp-guide', 'cl-compat', 'contribute'];
const DIR_FAMILIES = ['intro', 'map'];
const FAMILY_META = {
  intro: { title: '入门', route: '/intro/' },
  syntax: { title: '语法与函数', route: '/syntax/' },
  tutorial: { title: '教程', route: '/tutorial/' },
  libraries: { title: '标准库', route: '/libraries/' },
  'sicp-guide': { title: 'SICP 指南', route: '/sicp-guide/' },
  'cl-compat': { title: 'Common Lisp 兼容', route: '/cl-compat/' },
  contribute: { title: '如何贡献', route: '/contribute/' },
  map: { title: '语言地图', route: '/map/' },
  concepts: { title: '概念', route: '/concepts/' },
};

function walkOrg(dir, out = []) {
  for (const name of readdirSync(dir).sort()) {
    const full = join(dir, name);
    if (statSync(full).isDirectory()) walkOrg(full, out);
    else if (name.endsWith('.org')) out.push(full);
  }
  return out;
}

// marked 渲染器（v18 token 对象 API）：代码围栏带 .astro-code +
// data-language——与 shiki 产物同形（doc-rich.js 彩虹括号挂钩不变）；标题
// 带 slugOf 锚点（与 org 管线同一 CJK 保留规则，符号快捷导航可达）。注意
// **不带** data-zio-block：只有 org 管线（rehypeZioDoc）给正文 zio 块挂
// 编辑器；api/tools 的签名块在 Astro 时代就是纯展示（zio-blocks.ts 与
// doc-execution 都排除 [data-zio-signature] 内的块）。
const renderer = new marked.Renderer();
renderer.code = ({ text, lang }) => {
  const language = (lang ?? '').trim();
  const cls = language ? ` class="language-${language}"` : '';
  const preAttrs = language ? ` class="astro-code" data-language="${language}"` : '';
  return `<pre${preAttrs}><code${cls}>${escapeHtml(text)}</code></pre>\n`;
};
renderer.heading = function ({ tokens, depth }) {
  const text = this.parser.parseInline(tokens);
  const clean = text.replace(/<[^>]+>/g, '');
  return `<h${depth} id="${slugOf(clean)}">${text}</h${depth}>\n`;
};
function escapeHtml(s) {
  return String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}
marked.setOptions({ gfm: true, renderer });

// ── org 页面 ────────────────────────────────────────────────────────
const pages = {};
const familyOrder = {};

function addPage(id, family, rendered, filePath) {
  if (Object.hasOwn(pages, id)) {
    fail(`页面 id 重复：${id}（${filePath}）`);
    return;
  }
  if (!rendered.title || rendered.title === '未命名') {
    fail(`页面缺 #+TITLE：${id}（${filePath}）`);
  }
  if (!rendered.html || rendered.html.trim() === '') {
    fail(`页面正文为空：${id}（${filePath}）`);
  }
  pages[id] = {
    family,
    title: rendered.title,
    description: rendered.description,
    order: rendered.order,
    headings: rendered.headings,
    html: rendered.html,
  };
  (familyOrder[family] ??= []).push(id);
}

for (const family of SINGLE_FILE_FAMILIES) {
  const file = join(contentRoot, `${family}.org`);
  addPage(family, family, renderOrg(readFileSync(file, 'utf8'), { filePath: file }), file);
}
for (const family of DIR_FAMILIES) {
  for (const file of walkOrg(join(contentRoot, family))) {
    const rel = relative(join(contentRoot, family), file).replace(/\.org$/, '').replace(/\/index$/, '');
    // index.org 是族落点页：id 即裸族名（/intro/ 渲染它）。
    const id = rel === 'index' ? family : `${family}/${rel}`;
    addPage(id, family, renderOrg(readFileSync(file, 'utf8'), { filePath: file }), file);
  }
}
{
  // concepts/version-maps：唯一走站点路由的 concepts 语料（其余是双发行
  // 概念图的面）。URL /concepts/version-maps 原样保留。
  const file = join(contentRoot, 'concepts', 'version-maps.org');
  addPage('concepts/version-maps', 'concepts', renderOrg(readFileSync(file, 'utf8'), { filePath: file }), file);
}

// 族 order：按 #+ORDER 稳定排序（0 值沉底，同序按 id），index 页永远在首位。
const families = {};
for (const [family, meta] of Object.entries(FAMILY_META)) {
  const ids = familyOrder[family];
  if (!ids || ids.length === 0) {
    if (family !== 'concepts') fail(`族 ${family} 没有页面`);
    continue;
  }
  const sorted = [...ids].sort((a, b) => {
    const ia = a === family ? -1 : pages[a].order;
    const ib = b === family ? -1 : pages[b].order;
    return ia !== ib ? ia - ib : a.localeCompare(b);
  });
  families[family] = { title: meta.title, route: meta.route, order: sorted };
}

// ── 站内链接校验 ────────────────────────────────────────────────────
// 已知路由面：站点页面（/intro/<id>/…）、版本化概念（/v/<ver>/<lang>/…）、
// 旧 Astro concepts 路由（302 → /v/…）、API 族前缀、固定页面。
const KNOWN_PREFIXES = [
  '/intro', '/syntax', '/tutorial', '/libraries', '/sicp-guide', '/cl-compat',
  '/contribute', '/map', '/reference', '/tools', '/roadmap', '/agent',
  '/download', '/playground', '/blocks', '/session', '/v/', '/concepts',
];
function checkLinks(id) {
  const html = pages[id].html;
  for (const m of html.matchAll(/<a [^>]*href="([^"]+)"/g)) {
    const href = m[1];
    if (/^(?:[a-z][a-z\d+.-]*:|#)/i.test(href)) continue;
    const path = href.split(/[#?]/)[0].replace(/\/$/, '') || '/';
    if (path === '/') continue;
    if (pages[path.replace(/^\//, '')]) continue;
    if (KNOWN_PREFIXES.some((p) => path.startsWith(p))) continue;
    fail(`页面 ${id} 有悬空站内链接：${href}`);
  }
}
for (const id of Object.keys(pages)) checkLinks(id);

// ── 库与工具参考（;; doc 注释 → markdown → HTML）──────────────────
// 与 zio-lib-docs.mjs 的 body 构造逐字同形；markdown 渲染用 marked
// （astro 的 renderMarkdown 不可在构建器外复用——satteri 管线绑定 astro）。
function moduleEntry(dir, prefix, path) {
  const parsed = parseZioDoc(readFileSync(path, 'utf8'));
  const rel = prefix + relative(dir, path);
  const symbols = parsed.sections.flatMap((s) => s.symbols.map((x) => ({ name: x.name, kind: x.kind })));
  const body = [
    parsed.description,
    ...parsed.sections.map(
      (s) =>
        `## ${s.title}\n\n` +
        s.symbols
          .map(
            (sym) =>
              `### \`${sym.name}\`\n\n` +
              '<div data-zio-signature>\n\n```clojure\n' +
              `(${sym.kind} ${sym.name}${sym.args ? ' [' + sym.args + ']' : ''} …)\n` +
              '```\n\n</div>\n\n' +
              (sym.doc || '_无文档。_'),
          )
          .join('\n'),
    ),
  ].join('\n\n');
  const id = rel.replace(/\.zio$/, '').replace(/\//g, '-');
  if (!parsed.title) fail(`参考条目缺标题：${rel}`);
  return {
    id,
    title: parsed.title,
    file: rel,
    docFormat: parsed.docFormat,
    symbolCount: symbols.length,
    symbols,
    html: marked.parse(body),
  };
}

function walkZio(dir, out = []) {
  for (const name of readdirSync(dir).sort()) {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) walkZio(p, out);
    else if (name.endsWith('.zio')) out.push(p);
  }
  return out;
}

function collect(roots) {
  const entries = [];
  for (const { dir, prefix } of roots) {
    for (const path of walkZio(dir)) entries.push(moduleEntry(dir, prefix, path));
  }
  return entries;
}

// 符号 slug 表：函数地图详情页 URL（symbolSlug 规则）与 SSR 符号页路由
// 同源——SSR 端不做 slug 推导，直接查表。
const symbolsJson = JSON.parse(readFileSync(join(siteRoot, 'public', 'data', 'symbols.json'), 'utf8'));
const symbolSlugs = Object.fromEntries(slugTable(symbolsJson.map((x) => x.name)));

const api = collect([
  { dir: join(repoRoot, 'libs'), prefix: '' },
  { dir: join(repoRoot, 'langs', 'core', 'assets', 'std'), prefix: 'std/' },
]);
const tools = collect([{ dir: join(repoRoot, 'tools', 'zio'), prefix: '' }]);
api.sort((a, b) => a.file.localeCompare(b.file));

// ── 校验汇总 ────────────────────────────────────────────────────────
if (failures.length > 0) {
  console.error(`\n站点内容图校验未通过（${failures.length} 项）：`);
  for (const f of failures) console.error(`- ${f}`);
  process.exit(1);
}

const doc = {
  schema: 1,
  pages,
  families,
  home: { scenes, features, steps },
  roadmap: { statuses: featureStatuses, environments: featureEnvironments, features: roadmapFeatures, stages: roadmapStages },
  agent: { scenarios },
  "symbol-slugs": symbolSlugs,
  api,
  tools,
};

writeFileSync(outPath, JSON.stringify(doc, null, 1) + '\n');
const kb = Math.round(statSync(outPath).size / 1024);
console.log(
  `site-content.json: ${Object.keys(pages).length} 页面 / ${Object.keys(families).length} 族 / ` +
  `api ${api.length} 模块 / tools ${tools.length} 工具（${kb} KB）`,
);
