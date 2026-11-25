// star-map.ts — 星图客户端（site-star-map.org）。
//
// 读 /data/star-graph.json（与 SSR 的结构树/邻接同源）：首页画总览星空，
// 聚焦页左 dock 画 mini 总览并高亮当前节点；点击星球/节点即真实 SSR 导航
// （浏览器前进后退与深链接天然成立）。语义卡片/结构树/邻接列表是可达性
// 兜底——无 JS 时它们就是完整探索面，canvas 只做增强。prefers-reduced-motion
// 时一次静态绘制，不做任何动画。

type StarNode = {
  id: string;
  kind: string;
  module: string | null;
  parent: string | null;
  title: string;
  summary: string;
  route: string;
  children: string[];
  prereq: string[];
  related: string[];
  contrast: string[];
  functions: string[];
};

type StarGraph = {
  schema: number;
  modules: { id: string; title: string; route: string; summary: string }[];
  nodes: Record<string, StarNode>;
  edges: { from: string; to: string; kind: string }[];
};

type Pos = { x: number; y: number };
type Laid = { node: StarNode; pos: Pos; depth: number; size: number };
// 画布几何：中心 + 纵横两个方向的「贴边半径」（半径 1 = 到画布边）。
type Geom = { cx: number; cy: number; rx: number; ry: number; spacing: number };
type Box = { x: number; y: number; w: number; h: number };

// 模块级视图状态：布局一次，悬停联动与重绘共用。
let state: {
  graph: StarGraph;
  cv: HTMLCanvasElement;
  view: Map<string, Laid>;
  mode: 'home' | 'mini';
  current: Laid | null;
  hover: string | null;
} | null = null;

const canvas = document.querySelector<HTMLCanvasElement>('.star-canvas');
wireDockButtons();
if (canvas) boot();

function base(): string {
  const meta = document.querySelector<HTMLMetaElement>('meta[name="zt-base"]');
  return meta?.content ?? '/';
}

async function boot(): Promise<void> {
  const cv = canvas!;
  let graph: StarGraph | null = null;
  try {
    const res = await fetch(`${base()}data/star-graph.json`);
    if (res.ok) graph = (await res.json()) as StarGraph;
  } catch {
    graph = null;
  }
  if (!graph) {
    // 数据缺失：空舞台不留——首页星空整块收起（与禁用 JS 同一观感），语义兜底面照常可用。
    cv.closest('.star-stage')?.setAttribute('hidden', '');
    return;
  }
  const mode: 'home' | 'mini' = cv.dataset.starMode === 'mini' ? 'mini' : 'home';
  const currentRoute =
    document.querySelector<HTMLElement>('.star-shell')?.dataset.starCurrent ?? null;
  // 先占位 state（view 空），布局交给 ResizeObserver——模块脚本可能在
  // CSS 生效前执行（canvas 还是 300×150 默认尺寸），按当时尺寸布局会
  // 与样式生效后的真实命中坐标错位；RO 在 observe 时与每次尺寸变化后
  // 重布局重绘，命中测试与绘制永远同一份坐标。
  state = { graph, cv, view: new Map(), mode, current: null, hover: null };
  wireHoverSync();
  const ro = new ResizeObserver(() => {
    if (!state || state.cv !== cv) return;
    state.view = layout(graph, cv, mode);
    const byRoute = new Map<string, Laid>();
    for (const l of state.view.values()) byRoute.set(l.node.route.replace(/\/$/, ''), l);
    state.current = currentRoute ? byRoute.get(currentRoute.replace(/\/$/, '')) ?? null : null;
    redraw();
  });
  ro.observe(cv);
}

// ── 布局：确定性（同一份数据同一构图）────────────────────────────────
// 六个星球等分一周，各占一个扇形；卫星在「从星球向外」的扇形里逐层排开：
// 每一层按子节点数给各上级分配角度份额（子节点多的分册摊得开），子节点
// 在自己的份额里交错落到若干同心细环上。扇形互不重叠，相邻星球的卫星簇
// 就不会叠在一起。角度定下后按画布纵横分别缩放——仿射缩放保持射线的
// 先后次序，扇形依然互不相交，宽屏也就用得满。
const SECTOR_HALF = (26 * Math.PI) / 180; // 扇形半宽（等分是 30°，留 8° 间隙）
const PLANET_R = 0.42; // 星球环半径（贴边 = 1）
const LEAF_R = 0.6; // 第一层卫星的起始半径
const MAX_DEPTH = 3;

function project(g: Geom, angle: number, r: number): Pos {
  return { x: g.cx + Math.cos(angle) * r * g.rx, y: g.cy + Math.sin(angle) * r * g.ry };
}

// 角度范围 [a0, a1] 在半径 r 上的弦长——估一环能放几个点。
function chord(g: Geom, a0: number, a1: number, r: number): number {
  const p = project(g, a0, r);
  const q = project(g, a1, r);
  return Math.hypot(q.x - p.x, q.y - p.y);
}

function kidsOf(graph: StarGraph, id: string, placed: Set<string>): string[] {
  return (graph.nodes[id]?.children ?? []).filter((kid) => graph.nodes[kid] && !placed.has(kid));
}

function depthBelow(graph: StarGraph, id: string, placed: Set<string>, seen: Set<string>): number {
  if (seen.has(id) || !graph.nodes[id]) return 0;
  seen.add(id);
  let best = 0;
  for (const kid of kidsOf(graph, id, placed)) {
    best = Math.max(best, 1 + depthBelow(graph, kid, placed, seen));
  }
  return Math.min(best, MAX_DEPTH);
}

// 一层卫星：parents 的全部子节点落在角度范围 [a0, a1] 内，径向从 r0 起。
function placeLevel(
  graph: StarGraph,
  g: Geom,
  mode: 'home' | 'mini',
  a0: number,
  a1: number,
  parents: string[],
  r0: number,
  step: number,
  depth: number,
  placed: Map<string, Laid>,
): void {
  const groups = parents
    .map((id) => ({ id, kids: kidsOf(graph, id, new Set(placed.keys())) }))
    .filter((p) => p.kids.length > 0);
  if (groups.length === 0 || depth > MAX_DEPTH) return;
  const total = groups.reduce((sum, p) => sum + p.kids.length, 0);
  const size = depth === 1 ? (mode === 'mini' ? 2.2 : 3) : mode === 'mini' ? 1.5 : 2;
  const r1 = r0 + step * 0.85;
  let cursor = a0;
  for (const p of groups) {
    const width = ((a1 - a0) * p.kids.length) / total;
    const inner = cursor + width * 0.06;
    const outer = cursor + width * 0.94;
    cursor += width;
    const cap = Math.max(1, Math.floor(chord(g, inner, outer, r0) / g.spacing));
    const rings = Math.max(1, Math.ceil(p.kids.length / cap));
    p.kids.forEach((kid, j) => {
      const ring = j % rings; // 交错：相邻子节点落到不同环，簇更圆
      const inRing = Math.ceil((p.kids.length - ring) / rings);
      const slot = Math.floor(j / rings);
      const r = rings === 1 ? r0 : r0 + (ring * (r1 - r0)) / (rings - 1);
      const t = inRing === 1 ? 0.5 : slot / (inRing - 1);
      placed.set(kid, {
        node: graph.nodes[kid],
        pos: project(g, inner + (outer - inner) * t, r),
        depth,
        size,
      });
    });
    // 下一层接着排在同一份角度份额的外侧。
    placeLevel(graph, g, mode, inner, outer, p.kids, r0 + step, step, depth + 1, placed);
  }
}

function layout(graph: StarGraph, cv: HTMLCanvasElement, mode: 'home' | 'mini'): Map<string, Laid> {
  const placed = new Map<string, Laid>();
  const w = cv.clientWidth || 900;
  const h = cv.clientHeight || 600;
  const margin = mode === 'mini' ? 8 : 24;
  const g: Geom = {
    cx: w / 2,
    cy: h / 2,
    rx: Math.max(40, w / 2 - margin),
    ry: Math.max(40, h / 2 - margin),
    spacing: mode === 'mini' ? 7 : 15,
  };
  const n = Math.max(1, graph.modules.length);
  graph.modules.forEach((m, i) => {
    const node = graph.nodes[m.id];
    if (!node || placed.has(m.id)) return;
    const angle = -Math.PI / 2 + i * ((2 * Math.PI) / n);
    placed.set(m.id, { node, pos: project(g, angle, PLANET_R), depth: 0, size: mode === 'mini' ? 5 : 7 });
    const levels = depthBelow(graph, m.id, new Set(placed.keys()), new Set());
    if (levels === 0) return;
    const step = (1 - LEAF_R) / levels; // 各层平分「卫星起始半径 → 贴边」
    placeLevel(
      graph,
      g,
      mode,
      angle - SECTOR_HALF,
      angle + SECTOR_HALF,
      [m.id],
      LEAF_R,
      step,
      1,
      placed,
    );
  });
  return placed;
}

// ── 绘制 ────────────────────────────────────────────────────────────
// 「关系有名称」的图例色（RGB，绘制时按强调程度配透明度）。
const EDGE_RGB: Record<string, string> = {
  prerequisite: '96,165,250',
  related: '74,222,128',
  contrast: '251,146,60',
};

const KIND_COLORS: Record<string, string> = {
  concept: '#93C5FD',
  experiment: '#FCA5A5',
  function: '#A5B4FC',
  tool: '#C4B5FD',
  page: '#CBD5E1',
};

// 当前强调的节点：悬停的；没悬停时聚焦页强调当前节点（它所在的簇与关系
// 常亮，其余压暗——一眼看清「我在哪、和谁相关」）。
function emphasisId(): string | null {
  if (!state) return null;
  if (state.hover) return state.hover;
  return state.mode === 'mini' && state.current ? state.current.node.id : null;
}

// 强调一个节点时「不该被压暗」的范围：同簇 + 直接关系邻居 + 上下级。
function litSet(emph: StarNode, graph: StarGraph): { nodes: Set<string>; own: string | null } {
  const nodes = new Set<string>();
  const own = emph.kind === 'module' ? emph.id : emph.module;
  for (const n of Object.values(graph.nodes)) {
    if (n.module === own || n.id === own) nodes.add(n.id);
  }
  nodes.add(emph.id);
  for (const id of [...emph.children, ...emph.prereq, ...emph.related, ...emph.contrast]) nodes.add(id);
  if (emph.parent) nodes.add(emph.parent);
  return { nodes, own };
}

function overlaps(boxes: Box[], b: Box): boolean {
  return boxes.some((o) => b.x < o.x + o.w && o.x < b.x + b.w && b.y < o.y + o.h && o.y < b.y + b.h);
}

// 带底色的小标签；与已画的标签相撞就不画（返回 false）。
function drawTag(ctx: CanvasRenderingContext2D, text: string, x: number, y: number, boxes: Box[], w: number): boolean {
  const tw = ctx.measureText(text).width;
  const b: Box = { x: x - tw / 2 - 4, y: y - 11, w: tw + 8, h: 15 };
  if (b.x < 2 || b.x + b.w > w - 2 || overlaps(boxes, b)) return false;
  ctx.fillStyle = 'rgba(15,23,42,0.86)';
  ctx.fillRect(b.x, b.y, b.w, b.h);
  ctx.fillStyle = '#E2E8F0';
  ctx.textAlign = 'center';
  ctx.fillText(text, x, y);
  boxes.push(b);
  return true;
}

function clipText(text: string, max: number): string {
  const chars = Array.from(text);
  return chars.length > max ? `${chars.slice(0, max - 1).join('')}…` : text;
}

function redraw(): void {
  if (!state) return;
  const { graph, cv, view, mode, current } = state;
  const ctx = cv.getContext('2d');
  if (!ctx) return;
  const dpr = Math.min(2, window.devicePixelRatio || 1);
  const w = cv.clientWidth || 900;
  const h = cv.clientHeight || 600;
  cv.width = Math.max(1, Math.floor(w * dpr));
  cv.height = Math.max(1, Math.floor(h * dpr));
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  background(ctx, w, h);

  const emphId = emphasisId();
  const emph = emphId ? (graph.nodes[emphId] ?? null) : null;
  const lit = emph ? litSet(emph, graph) : null;
  const litNode = (id: string | null): boolean => !lit || (id !== null && lit.nodes.has(id));

  // 包含边：沿包含链连到直接上级（没有上级记录时连到星球）。强调时别簇
  // 的线一并压暗。
  for (const l of view.values()) {
    if (l.depth === 0) continue;
    const parent = (l.node.parent && view.get(l.node.parent)) || view.get(l.node.module ?? '');
    if (!parent) continue;
    const own = !lit || lit.own === l.node.module;
    ctx.strokeStyle = `rgba(148,163,184,${(l.depth === 1 ? 0.34 : 0.18) * (own ? 1 : 0.3)})`;
    ctx.lineWidth = l.depth === 1 ? 1 : 0.6;
    ctx.beginPath();
    ctx.moveTo(parent.pos.x, parent.pos.y);
    ctx.lineTo(l.pos.x, l.pos.y);
    ctx.stroke();
  }

  // 关系边（前置/相关/对照）：平时只留一层淡淡的纹理；强调某个节点时
  // 与它相连的关系按名称亮起，其余几乎隐去——不悬停是一片安静的星空，
  // 悬停才讲「它和谁有关系」。
  for (const e of graph.edges) {
    if (e.kind === 'contains') continue;
    const a = view.get(e.from);
    const b = view.get(e.to);
    if (!a || !b) continue;
    const rgb = EDGE_RGB[e.kind] ?? '148,163,184';
    let alpha = 0.14;
    let width = 0.8;
    if (lit) {
      const touched = e.from === emphId || e.to === emphId;
      const inCluster = emph?.kind === 'module' && a.node.module === lit.own && b.node.module === lit.own;
      alpha = touched ? 0.95 : inCluster ? 0.5 : 0.04;
      width = touched ? 1.6 : 1;
    }
    ctx.strokeStyle = `rgba(${rgb},${alpha})`;
    ctx.lineWidth = width;
    ctx.setLineDash([4, 4]);
    ctx.beginPath();
    ctx.moveTo(a.pos.x, a.pos.y);
    ctx.lineTo(b.pos.x, b.pos.y);
    ctx.stroke();
  }
  ctx.setLineDash([]);

  // 节点：模块星带光晕与星芒；其余按 kind 着色。
  for (const l of view.values()) {
    const dim = litNode(l.node.id) ? 1 : 0.28;
    if (l.depth === 0) drawModuleStar(ctx, l, w, h, dim);
    else drawDot(ctx, l, dim);
  }

  // 一级星球标签常显；它们的占位先登记，卫星标签不许压上去。正下方那个
  // 星球的卫星在它下方，标签改画到内侧（朝画布中心）。窄画布上星球挨得
  // 近、名字会压到卫星点：字号收一档，名字下垫一块深色底。
  const boxes: Box[] = [];
  const plate = w < 640;
  const planetFs = mode === 'mini' ? 10 : plate ? 12 : 13;
  ctx.font = `600 ${planetFs}px ui-sans-serif, system-ui, sans-serif`;
  ctx.textAlign = 'center';
  const count = Math.max(1, graph.modules.length);
  graph.modules.forEach((m, i) => {
    const l = view.get(m.id);
    if (!l) return;
    const bottom = Math.sin(-Math.PI / 2 + i * ((2 * Math.PI) / count)) > 0.7;
    const y = l.pos.y + (bottom ? -(mode === 'mini' ? 13 : 17) : mode === 'mini' ? 16 : 22);
    const tw = ctx.measureText(m.title).width;
    if (plate) {
      ctx.fillStyle = 'rgba(7,11,20,0.84)';
      ctx.beginPath();
      const px = l.pos.x - tw / 2 - 5;
      const py = y - planetFs + 1;
      if (typeof ctx.roundRect === 'function') ctx.roundRect(px, py, tw + 10, planetFs + 5, 4);
      else ctx.rect(px, py, tw + 10, planetFs + 5);
      ctx.fill();
    }
    ctx.fillStyle = `rgba(241,245,249,${lit && lit.own !== m.id ? 0.5 : 0.95})`;
    ctx.fillText(m.title, l.pos.x, y);
    boxes.push({ x: l.pos.x - tw / 2 - 2, y: y - 12, w: tw + 4, h: 15 });
  });

  // 悬停 / 当前节点的标签跟随。
  const hoverL = state.hover ? view.get(state.hover) : null;
  if (hoverL && hoverL.depth > 0) {
    ctx.strokeStyle = '#FDE68A';
    ctx.lineWidth = 2;
    ctx.beginPath();
    ctx.arc(hoverL.pos.x, hoverL.pos.y, hoverL.size + 7, 0, Math.PI * 2);
    ctx.stroke();
    ctx.font = `600 ${mode === 'mini' ? 10 : 12}px ui-sans-serif, system-ui, sans-serif`;
    drawTag(ctx, clipText(hoverL.node.title, mode === 'mini' ? 10 : 18), hoverL.pos.x, hoverL.pos.y - 12, boxes, w);
  } else if (hoverL && mode === 'home') {
    // 悬停星球：亮出它的直接子节点（放不下的略去——点进去还有完整的树）。
    ctx.font = '500 11px ui-sans-serif, system-ui, sans-serif';
    ctx.fillStyle = 'rgba(226,232,240,0.88)';
    let shown = 0;
    for (const kid of hoverL.node.children) {
      const k = view.get(kid);
      if (!k) continue;
      if (drawTag(ctx, clipText(k.node.title, 12), k.pos.x, k.pos.y - 9, boxes, w)) shown += 1;
      if (shown >= 24) break;
    }
  }

  // 当前节点（mini 视图）：金色圈定 + 名字。
  if (current && current.depth > 0) {
    ctx.strokeStyle = '#FDE68A';
    ctx.lineWidth = 1.5;
    ctx.beginPath();
    ctx.arc(current.pos.x, current.pos.y, current.size + 3.5, 0, Math.PI * 2);
    ctx.stroke();
    if (!hoverL) {
      ctx.font = '600 10px ui-sans-serif, system-ui, sans-serif';
      drawTag(ctx, clipText(current.node.title, 10), current.pos.x, current.pos.y + 17, boxes, w);
    }
  }
}

function background(ctx: CanvasRenderingContext2D, w: number, h: number): void {
  const g = ctx.createRadialGradient(w / 2, h / 2, 0, w / 2, h / 2, Math.max(w, h) * 0.75);
  g.addColorStop(0, '#101728');
  g.addColorStop(1, '#070B14');
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, w, h);
  // 背景小星（确定性撒点，不参与交互）。位置用带雪崩效应的整数混合，
  // 不是字符串哈希——相近种子经弱哈希会落在同一条直线上，星空里看得出
  // 几道斜线。
  for (let i = 0; i < 130; i++) {
    const rx = mix(i, 1) * w;
    const ry = mix(i, 2) * h;
    const r = 0.4 + mix(i, 3) * 1.1;
    ctx.fillStyle = `rgba(226,232,240,${0.18 + mix(i, 4) * 0.4})`;
    ctx.beginPath();
    ctx.arc(rx, ry, r, 0, Math.PI * 2);
    ctx.fill();
  }
}

// 整数混合（两个 32 位 → [0, 1)）：连续的 i 得到互不相关的值。
function mix(i: number, salt: number): number {
  let h = Math.imul(i, 0x9e3779b1) ^ Math.imul(salt + 1, 0x85ebca77);
  h = Math.imul(h ^ (h >>> 16), 0x85ebca6b);
  h = Math.imul(h ^ (h >>> 13), 0xc2b2ae35);
  h ^= h >>> 16;
  return (h >>> 0) / 4294967296;
}

function drawModuleStar(ctx: CanvasRenderingContext2D, l: Laid, w: number, h: number, dim: number): void {
  const { x, y } = l.pos;
  const r = Math.max(6, Math.min(w, h) * 0.016);
  ctx.globalAlpha = dim;
  const glow = ctx.createRadialGradient(x, y, 0, x, y, r * 4);
  glow.addColorStop(0, 'rgba(125,211,252,0.5)');
  glow.addColorStop(1, 'rgba(125,211,252,0)');
  ctx.fillStyle = glow;
  ctx.beginPath();
  ctx.arc(x, y, r * 4, 0, Math.PI * 2);
  ctx.fill();
  ctx.fillStyle = '#E0F2FE';
  ctx.beginPath();
  ctx.arc(x, y, r, 0, Math.PI * 2);
  ctx.fill();
  ctx.strokeStyle = 'rgba(224,242,254,0.75)';
  ctx.lineWidth = 1;
  ctx.beginPath();
  ctx.moveTo(x - r * 2.6, y);
  ctx.lineTo(x + r * 2.6, y);
  ctx.moveTo(x, y - r * 2.6);
  ctx.lineTo(x, y + r * 2.6);
  ctx.stroke();
  ctx.globalAlpha = 1;
}

function drawDot(ctx: CanvasRenderingContext2D, l: Laid, dim: number): void {
  ctx.fillStyle = KIND_COLORS[l.node.kind] ?? '#CBD5E1';
  ctx.globalAlpha = (l.depth >= 2 ? 0.7 : 0.95) * dim;
  ctx.beginPath();
  ctx.arc(l.pos.x, l.pos.y, l.size, 0, Math.PI * 2);
  ctx.fill();
  ctx.globalAlpha = 1;
}

// ── 交互：最近邻命中 + 悬停联动 + 点击导航（真实 SSR 路由） ──────────
function bindPointer(): void {
  if (!state) return;
  const { cv, mode } = state;
  const reach = mode === 'mini' ? 9 : 13;
  const near = (ev: PointerEvent): Laid | null => {
    if (!state) return null;
    const rect = cv.getBoundingClientRect();
    const x = ev.clientX - rect.left;
    const y = ev.clientY - rect.top;
    let best: Laid | null = null;
    let bestD = Infinity;
    for (const l of state.view.values()) {
      const d = Math.hypot(l.pos.x - x, l.pos.y - y);
      const limit = l.depth === 0 ? reach + (mode === 'mini' ? 4 : 5) : reach;
      if (d < limit && d < bestD) {
        bestD = d;
        best = l;
      }
    }
    return best;
  };
  cv.addEventListener('pointermove', (ev) => {
    const l = near(ev);
    cv.style.cursor = l ? 'pointer' : 'default';
    // 悬停提示走原生 title（无障碍兜底）；标签由重绘画在画布上。
    if (l) cv.title = `${l.node.title} — ${l.node.summary}`;
    else cv.removeAttribute('title');
    const id = l?.node.id ?? null;
    if (id !== state?.hover) {
      if (state) state.hover = id;
      redraw();
    }
  });
  cv.addEventListener('pointerleave', () => {
    cv.removeAttribute('title');
    if (state && state.hover) {
      state.hover = null;
      redraw();
    }
  });
  cv.addEventListener('click', (ev) => {
    const l = near(ev);
    if (l) window.location.assign(l.node.route);
  });
}

// ── 右栏邻接/左栏结构树/顶栏星球的悬停 → canvas 同步强调 ─────────────
function wireHoverSync(): void {
  if (!state) return;
  document.querySelectorAll<HTMLAnchorElement>('[data-star-id]').forEach((a) => {
    a.addEventListener('mouseenter', () => {
      if (!state) return;
      state.hover = a.dataset.starId ?? null;
      redraw();
    });
    a.addEventListener('mouseleave', () => {
      if (!state || !state.hover) return;
      state.hover = null;
      redraw();
    });
  });
  bindPointer();
}

// ── 窄屏抽屉：「总览 / 关联」按钮开合，两个抽屉互斥 ───────────────────
function wireDockButtons(): void {
  const closeAll = (): void => {
    document.querySelectorAll<HTMLElement>('#starLeft.open, #starRight.open').forEach((el) => {
      // 元素一变成 visibility:hidden 浏览器就把焦点丢回 body：焦点原本在抽屉里的话，
      // 关上后还给对应的「总览／关联」按钮。
      const hadFocus = el.contains(document.activeElement);
      el.classList.remove('open');
      if (hadFocus) document.querySelector<HTMLButtonElement>(`.star-dock-btn[data-dock="${el.id}"]`)?.focus();
    });
    document.querySelectorAll<HTMLButtonElement>('.star-dock-btn').forEach((b) => {
      b.setAttribute('aria-expanded', 'false');
    });
  };
  document.querySelectorAll<HTMLButtonElement>('.star-dock-btn').forEach((btn) => {
    const target = document.getElementById(btn.dataset.dock ?? '');
    if (!target) return;
    btn.addEventListener('click', () => {
      const open = !target.classList.contains('open');
      closeAll();
      target.classList.toggle('open', open);
      btn.setAttribute('aria-expanded', String(open));
      // 打开后把焦点送进抽屉：右栏在 DOM 里排在正文后面，不送的话要 Tab 完整篇
      // 正文才到得了它。关上时由 Esc 或关闭键把焦点还给这个按钮。
      if (open) target.querySelector<HTMLElement>('a[href], button')?.focus();
    });
  });
  document.querySelectorAll<HTMLButtonElement>('.star-adj-close, .star-left-close').forEach((btn) => {
    btn.addEventListener('click', closeAll);
  });
  // 点到抽屉和按钮之外就收起（桌面端抽屉本就是常驻栏，不受影响）。
  document.addEventListener('click', (ev) => {
    const t = ev.target;
    if (t instanceof Element && t.closest('.star-left, .star-right, .star-dock-btn')) return;
    closeAll();
  });
}

export {};
