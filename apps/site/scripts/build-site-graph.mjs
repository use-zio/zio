// build-site-graph.mjs — 站点内容图：docs 语料（org）+ 结构化页面数据 → site-content.json
//
// zioge SSR 重写的内容管线（ADR-048 §6：构建期工具链保留，请求期不依赖
// Node）。org → HTML 的 uniorg 管线原样复用（org-render.mjs）；库与
// 工具的 `;;` doc 注释沿用 zio-lib-docs 的解析，markdown 体经 marked 渲染
// （代码围栏带 .astro-code 类，客户端 doc-rich.js 挂钩不变）。
//
// 产物 public/data/site-content.json 由 apps/server/site.zio 在启动期加载：
//   schema 1:
//     pages     {id: {family,title,description,order,html,headings,graph?}}
//               graph = 页面头部声明的星图归属与关系（没声明过的页不带该键）：
//                 {module, prerequisite, related, contrast, functions}
//     families  {key: {title,route,order:[id…],module}}  —— 族目录（落点页 + 页面序；module = 所属星球）
//     home      {scenes,features,steps}
//     roadmap   {statuses,environments,features,stages}
//     agent     {scenarios,cards}
//     api       [模块…]（libs/ + 内嵌 std，zio-lib-docs 同形状 + html + headings）
//     tools     [工具…]（tools/zio，同上；headings 取自渲染结果的 h2/h3）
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
import { featureStatuses, featureEnvironments, roadmapFeatures, roadmapStages, roadmapGroups } from '../src/data/roadmap.mjs';
import { benchmarksData } from '../src/data/benchmarks.mjs';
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
// id "<dir>/<name>"（index.org → 裸族名，即族落点页）。教程与语法参考是
// 目录族：落点页 + 章节页（章节页在头部声明前置/相关/关联函数）。concepts/
// 只有 version-maps 一个页面走站点路由（其余归 concepts-graph 双发行面）。
const SINGLE_FILE_FAMILIES = ['libraries', 'sicp-guide', 'cl-compat', 'contribute'];
const DIR_FAMILIES = ['intro', 'map', 'tutorial', 'syntax'];
const FAMILY_META = {
  intro: { title: '入门', route: '/intro/' },
  syntax: { title: '语法参考', route: '/syntax/' },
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
// 编辑器；api/tools 的签名块一直是纯展示（zio-blocks.ts 与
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

// 头部声明 → 星图字段。列表值以空白分隔；语言地图的 #+RELATED 沿用其
// 既有约定（逗号分隔的裸主题 id），所以两种分隔都接受，解析在
// build-star-graph.mjs。只有声明过至少一项的页面才带 graph 键。
const list = (value) => (value ? value.split(/[\s,]+/).filter(Boolean) : []);
function graphOf(meta) {
  const graph = {
    module: meta.MODULE ?? null,
    prerequisite: list(meta.PREREQUISITE),
    related: list(meta.RELATED),
    contrast: list(meta.CONTRAST),
    functions: list(meta.FUNCTIONS),
  };
  const declared = Object.values(graph).some((v) => (Array.isArray(v) ? v.length > 0 : v !== null));
  return declared ? graph : null;
}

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
  const graph = graphOf(rendered.meta ?? {});
  pages[id] = {
    family,
    title: rendered.title,
    description: rendered.description,
    order: rendered.order,
    headings: rendered.headings,
    html: rendered.html,
    ...(graph ? { graph } : {}),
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

// 族 → 星球：取落点页的 #+MODULE；没有落点页的族取首页的。族没有声明
// 星球时不在这里报错——留给 build-star-graph.mjs（那里知道全部星球 id）。
for (const meta of Object.values(families)) {
  meta.module = pages[meta.order[0]]?.graph?.module ?? null;
}

// ── 库与工具参考（;; doc 注释 → markdown → HTML）──────────────────
// 与 zio-lib-docs.mjs 的 body 构造逐字同形；markdown 渲染用 marked
// （构建期渲染不进请求期，见 ADR-048 §6 的边界）。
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
    headings: headingsOf(marked.parse(body)),
    html: marked.parse(body),
  };
}

// 标题清单（右栏目录用）：从渲染结果取 h2/h3 的 id 与文字——渲染器的 id
// 是 slugOf(纯文字)，与 org 页面的 headings 同形。
function headingsOf(html) {
  const out = [];
  for (const m of html.matchAll(/<h([23]) id="([^"]*)">([\s\S]*?)<\/h\1>/g)) {
    out.push({ depth: Number(m[1]), id: m[2], text: m[3].replace(/<[^>]+>/g, '') });
  }
  return out;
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
// 同源——SSR 端不做 slug 推导，直接查表。两张方向都要：symbol-slugs
//（名字 → slug）给链接用，slugs-symbol（slug → 名字）给符号页按 URL 段
// 查定义用——名字含 URL 不安全字符的符号（*、->、char? …）slug ≠ 名字，
// 拿 slug 去查「名字 → slug」表会查空。
const symbolsJson = JSON.parse(readFileSync(join(siteRoot, 'public', 'data', 'symbols.json'), 'utf8'));
const slugMap = slugTable(symbolsJson.map((x) => x.name));
const symbolSlugs = Object.fromEntries(slugMap);
const slugsSymbol = Object.fromEntries([...slugMap].map(([name, slug]) => [slug, name]));

const api = collect([
  { dir: join(repoRoot, 'libs'), prefix: '' },
  { dir: join(repoRoot, 'langs', 'core', 'assets', 'std'), prefix: 'std/' },
]);
const tools = collect([{ dir: join(repoRoot, 'tools', 'zio'), prefix: '' }]);
api.sort((a, b) => a.file.localeCompare(b.file));

// ── 站内链接校验 ────────────────────────────────────────────────────
// 已知路由面与 apps/server 的分发逐项对应——不按前缀放行（/libraries/rill
// 这类落在已知前缀下的 404 就是前缀放行漏出去的）：
//   站点页面 /<id>/、固定页、库与工具详情、函数 slug 页、版本化概念/实验
//   （概念可向早期版本继承）、旧站线路由的 302 别名。
// org 正文与结构化数据（首页清单、能力路线链接）里的站内链接都必须落在
// 这个面上——悬空内链即构建失败，不发布 404。
const cg = JSON.parse(readFileSync(join(siteRoot, 'public', 'data', 'concepts-graph.json'), 'utf8'));
const FIXED_ROUTES = new Set([
  '/', '/welcome', '/manual', '/map', '/reference', '/reference/functions', '/tools', '/roadmap', '/benchmarks', '/agent',
  '/download', '/playground', '/blocks', '/search', '/session', '/concepts/version-maps',
]);
const apiIds = new Set(api.map((m) => m.id));
const toolIds = new Set(tools.map((t) => t.id));
const slugSet = new Set(slugMap.values());
const conceptAt = new Set(cg.concepts.map((c) => `${c.version}/${c.lang}/${c.id}`));
const experimentAt = new Set((cg.experiments ?? []).map((e) => `${e.lang}/${e.id}`));
const versionIndex = new Map(cg.versions.map((v, i) => [v, i]));
const langSet = new Set(cg.languages);
// 概念继承：≤ ver 的最近正文可用（服务端 content--resolve 的只读镜像）。
const conceptResolves = (ver, lang, id) =>
  versionIndex.has(ver) && langSet.has(lang) &&
  cg.versions.some((v) => versionIndex.get(v) <= versionIndex.get(ver) && conceptAt.has(`${v}/${lang}/${id}`));
const versionLangOk = (ver, lang) => versionIndex.has(ver) && langSet.has(lang);

function knownRoute(path) {
  if (FIXED_ROUTES.has(path)) return true;
  if (pages[path.slice(1)]) return true;
  let m;
  if ((m = path.match(/^\/reference\/([^/]+)$/))) return m[1] === 'functions' || apiIds.has(m[1]);
  if ((m = path.match(/^\/reference\/functions\/([^/]+)$/))) return slugSet.has(m[1]);
  if ((m = path.match(/^\/tools\/([^/]+)$/))) return toolIds.has(m[1]);
  if ((m = path.match(/^\/v\/([^/]+)\/([^/]+)$/))) return versionLangOk(m[1], m[2]);
  if ((m = path.match(/^\/v\/([^/]+)\/([^/]+)\/concepts(?:\/([^/]+))?$/))) {
    return m[3] === undefined ? versionLangOk(m[1], m[2]) : conceptResolves(m[1], m[2], m[3]);
  }
  if ((m = path.match(/^\/v\/([^/]+)\/([^/]+)\/experiments\/([^/]+)$/))) {
    return versionLangOk(m[1], m[2]) && experimentAt.has(`${m[2]}/${m[3]}`);
  }
  // 旧站线路由：/concepts/<ver>/<lang>[/<id>] 与 /experiments/<lang>/<id>
  // 302 到版本化路由（router.zio）——目标必须真实存在。
  if ((m = path.match(/^\/concepts\/(v[^/]+)\/([a-z]{2})(?:\/([^/]+))?$/))) {
    return m[3] === undefined ? versionLangOk(m[1], m[2]) : conceptResolves(m[1], m[2], m[3]);
  }
  if ((m = path.match(/^\/experiments\/(en|zh)\/([^/]+)$/))) return experimentAt.has(`${m[1]}/${m[2]}`);
  return false;
}

function checkHref(where, href) {
  if (href.startsWith('#') || href.startsWith('//') || /^[a-z][a-z\d+.-]*:/i.test(href)) return;
  let path = href.replace(/&amp;/g, '&').split(/[#?]/)[0];
  try {
    path = decodeURIComponent(path);
  } catch {
    fail(`${where} 有无法解码的站内链接：${href}`);
    return;
  }
  path = path.replace(/\/$/, '');
  if (!knownRoute(path)) fail(`${where} 有悬空站内链接：${href}`);
}
for (const id of Object.keys(pages)) {
  for (const m of pages[id].html.matchAll(/<a [^>]*href="([^"]+)"/g)) checkHref(`页面 ${id}`, m[1]);
}
for (const [where, href] of [
  ...[...scenes, ...features, ...steps].map((x) => ['首页清单', x.href]),
  ...roadmapFeatures.flatMap((f) => (f.links ?? []).map((l) => [`能力 ${f.id}`, l.path])),
]) {
  checkHref(where, href);
}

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
  roadmap: { statuses: featureStatuses, environments: featureEnvironments, groups: roadmapGroups, features: roadmapFeatures, stages: roadmapStages },
  benchmarks: benchmarksData,
  agent: { scenarios },
  "symbol-slugs": symbolSlugs,
  "slugs-symbol": slugsSymbol,
  api,
  tools,
};

writeFileSync(outPath, JSON.stringify(doc, null, 1) + '\n');
const kb = Math.round(statSync(outPath).size / 1024);
console.log(
  `site-content.json: ${Object.keys(pages).length} 页面 / ${Object.keys(families).length} 族 / ` +
  `api ${api.length} 模块 / tools ${tools.length} 工具（${kb} KB）`,
);
