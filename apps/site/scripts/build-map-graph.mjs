// 语言地图构建脚本：apps/site/content/map/*.org → public/data/map-graph.json
//
// 每个文件是一个节点：#+PARENT 声明父节点（根节点除外，且全图只允许一个
// 根），#+CATEGORY 分类着色，#+SUMMARY 单行摘要（节点悬停与详情头部），
// #+RELATED 逗号分隔的相关节点（渲染为虚线，区分父子实线）。正文是节点
// 详情（概念 / 设计思路 / 延伸知识），经 renderOrg 渲染成 HTML 内嵌进
// JSON——图页只 fetch 一个文件，详情零二次请求。
//
// 任何悬空引用（父或相关目标不存在）在构建期直接失败：地图的一致性是
// 构建合同，不是运行时惊喜。
import { mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join } from 'node:path';
import { renderOrg } from '../src/lib/org-render.mjs';

const mapDir = fileURLToPath(new URL('../content/map/', import.meta.url));
const outDir = fileURLToPath(new URL('../public/data/', import.meta.url));
const outFile = join(outDir, 'map-graph.json');

const nodes = [];
const relatedEdges = [];
for (const name of readdirSync(mapDir).filter((f) => f.endsWith('.org')).sort()) {
  const file = join(mapDir, name);
  const source = readFileSync(file, 'utf8');
  // 注意 `+` 必须转义：`#+` 在正则里是"一个或多个 #"，org 关键字是字面量 "#+"。
  const keyword = (key) => source.match(new RegExp(`^#\\+${key}:\\s*(.*)$`, 'm'))?.[1]?.trim() ?? null;
  const rendered = renderOrg(source, { filePath: file });
  nodes.push({
    id: name.replace(/\.org$/, ''),
    title: rendered.title,
    parent: keyword('PARENT'),
    category: keyword('CATEGORY') ?? 'root',
    status: keyword('STATUS'),
    summary: keyword('SUMMARY') ?? rendered.description,
    order: rendered.order,
    html: rendered.html,
  });
  const related = keyword('RELATED');
  if (related) {
    for (const target of related.split(',').map((t) => t.trim()).filter(Boolean)) {
      relatedEdges.push({ from: name.replace(/\.org$/, ''), to: target, kind: 'related' });
    }
  }
}

const ids = new Set(nodes.map((n) => n.id));
for (const node of nodes) {
  if (node.parent && !ids.has(node.parent)) {
    throw new Error(`map node ${node.id}: parent "${node.parent}" does not exist`);
  }
}
for (const edge of relatedEdges) {
  if (!ids.has(edge.to)) {
    throw new Error(`related edge ${edge.from} → ${edge.to}: target does not exist`);
  }
}
const roots = nodes.filter((n) => !n.parent);
if (roots.length !== 1) {
  throw new Error(`expected exactly one root node, found: ${roots.map((r) => r.id).join(', ') || '(none)'}`);
}

mkdirSync(outDir, { recursive: true });
writeFileSync(outFile, JSON.stringify({
  schema: 1,
  nodes: nodes.sort((a, b) => a.id.localeCompare(b.id)),
  edges: [
    ...nodes.filter((n) => n.parent).map((n) => ({ from: n.parent, to: n.id, kind: 'tree' })),
    ...relatedEdges,
  ],
}, null, 2) + '\n');
console.log(`map graph: ${nodes.length} nodes, ${relatedEdges.length} related edges`);
