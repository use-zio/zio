// star-map.ts — 星图客户端（site-star-map.org）。
//
// 读 /data/star-graph.json（与 SSR 邻接同源），首页画总览星空，聚焦页左
// dock 画 mini 总览并高亮当前节点；点击星球/节点即真实 SSR 导航（浏览器
// 前进后退与深链接天然成立）。语义卡片/邻接列表是可达性兜底——无 JS 时
// 它们就是完整探索面；canvas 只做增强。prefers-reduced-motion 时一次静
// 态绘制，不做任何动画。

type StarNode = {
  id: string;
  kind: string;
  module: string | null;
  title: string;
  summary: string;
  route: string;
  children: string[];
  prereq: string[];
  related: string[];
  contrast: string[];
};

type StarGraph = {
  schema: number;
  modules: { id: string; title: string; route: string; summary: string }[];
  nodes: Record<string, StarNode>;
  edges: { from: string; to: string; kind: string }[];
};

type Pos = { x: number; y: number };
type Laid = { node: StarNode; pos: Pos; depth: number; size: number };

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
  if (!graph) return; // 数据缺失：语义兜底面照常可用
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

// ── 布局：确定性（同一份数据同一构图）。模块星置于椭圆环，子节点围绕 ──
// 母星成簇（黄金角散布），孙节点再外扩一圈。坐标为画布像素。
function hash(s: string): number {
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return (h >>> 0) / 4294967295;
}

function layout(graph: StarGraph, cv: HTMLCanvasElement, mode: 'home' | 'mini'): Map<string, Laid> {
  const placed = new Map<string, Laid>();
  const w = cv.clientWidth || 900;
  const h = cv.clientHeight || 600;
  const cx = w / 2;
  const cy = h / 2;
  const R = Math.min(w, h) * 0.3;

  graph.modules.forEach((m, i) => {
    const node = graph.nodes[m.id];
    if (!node || placed.has(m.id)) return;
    const angle = (-90 + i * (360 / Math.max(1, graph.modules.length))) * (Math.PI / 180);
    const mx = cx + Math.cos(angle) * R * (w >= h ? 1.45 : 1);
    const my = cy + Math.sin(angle) * R * (h > w ? 1.3 : 1);
    placed.set(m.id, { node, pos: { x: mx, y: my }, depth: 0, size: 6 });
    placeChildren(graph, node, { x: mx, y: my }, 1, placed, w, h);
  });
  return placed;
}

function placeChildren(
  graph: StarGraph,
  parent: StarNode,
  ppos: Pos,
  depth: number,
  placed: Map<string, Laid>,
  w: number,
  h: number,
): void {
  const kids = parent.children.filter((id) => graph.nodes[id] && !placed.has(id));
  const ring = Math.min(w, h) * 0.13;
  kids.forEach((id, i) => {
    const seed = hash(id);
    const angle = seed * Math.PI * 2 + ((i * 2.399963) % (Math.PI * 2));
    const dist = ring * (0.85 + 0.4 * ((i % 3) / 2)) + (depth - 1) * Math.min(w, h) * 0.03;
    const pos = { x: ppos.x + Math.cos(angle) * dist, y: ppos.y + Math.sin(angle) * dist * 0.92 };
    const node = graph.nodes[id];
    placed.set(id, { node, pos, depth, size: depth === 1 ? 2.8 : 1.9 });
    if (depth < 2) placeChildren(graph, node, pos, depth + 1, placed, w, h);
  });
}

// ── 绘制 ────────────────────────────────────────────────────────────
const EDGE_COLORS: Record<string, string> = {
  prerequisite: 'rgba(96,165,250,0.5)',
  related: 'rgba(74,222,128,0.42)',
  contrast: 'rgba(251,146,60,0.5)',
};

const KIND_COLORS: Record<string, string> = {
  concept: '#93C5FD',
  experiment: '#FCA5A5',
  function: '#A5B4FC',
  tool: '#C4B5FD',
  page: '#CBD5E1',
};

function redraw(): void {
  if (!state) return;
  const { graph, cv, view, mode, current, hover } = state;
  const ctx = cv.getContext('2d');
  if (!ctx) return;
  const dpr = Math.min(2, window.devicePixelRatio || 1);
  const w = cv.clientWidth || 900;
  const h = cv.clientHeight || 600;
  cv.width = Math.max(1, Math.floor(w * dpr));
  cv.height = Math.max(1, Math.floor(h * dpr));
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  background(ctx, w, h);

  // 包含边：模块→子 强，子→孙 弱。
  for (const l of view.values()) {
    if (l.depth === 0) continue;
    const parent = view.get(l.node.module ?? '');
    if (!parent) continue;
    ctx.strokeStyle = l.depth === 1 ? 'rgba(148,163,184,0.34)' : 'rgba(148,163,184,0.18)';
    ctx.lineWidth = l.depth === 1 ? 1 : 0.6;
    ctx.beginPath();
    ctx.moveTo(parent.pos.x, parent.pos.y);
    ctx.lineTo(l.pos.x, l.pos.y);
    ctx.stroke();
  }

  // 概念关系边：前置/相关/对照（虚线着色，设计「关系有名称」的图例色）。
  ctx.setLineDash([4, 4]);
  for (const e of graph.edges) {
    if (e.kind === 'contains') continue;
    const a = view.get(e.from);
    const b = view.get(e.to);
    if (!a || !b) continue;
    ctx.strokeStyle = EDGE_COLORS[e.kind] ?? 'rgba(148,163,184,0.4)';
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(a.pos.x, a.pos.y);
    ctx.lineTo(b.pos.x, b.pos.y);
    ctx.stroke();
  }
  ctx.setLineDash([]);

  // 节点：模块星带光晕与星芒；其余按 kind 着色。
  for (const l of view.values()) {
    if (l.depth === 0) drawModuleStar(ctx, l, w, h);
    else drawDot(ctx, l);
  }

  // 一级星球标签常显；悬停/当前节点标签跟随。
  ctx.font = `600 ${mode === 'mini' ? 10 : 13}px ui-sans-serif, system-ui, sans-serif`;
  ctx.textAlign = 'center';
  for (const m of graph.modules) {
    const l = view.get(m.id);
    if (!l) continue;
    ctx.fillStyle = 'rgba(241,245,249,0.95)';
    ctx.fillText(m.title, l.pos.x, l.pos.y + (mode === 'mini' ? 16 : 22));
  }

  // 悬停联动（右栏/左栏链接 → canvas）：画标记环与标签。
  const hoverL = hover ? view.get(hover) : null;
  if (hoverL) {
    ctx.strokeStyle = '#FDE68A';
    ctx.lineWidth = 2;
    ctx.beginPath();
    ctx.arc(hoverL.pos.x, hoverL.pos.y, (hoverL.depth === 0 ? 9 : hoverL.size + 4) + 3, 0, Math.PI * 2);
    ctx.stroke();
    if (hoverL.depth > 0) {
      ctx.fillStyle = 'rgba(15,23,42,0.85)';
      const label = hoverL.node.title;
      const tw = ctx.measureText(label).width;
      const tx = Math.min(Math.max(hoverL.pos.x, tw / 2 + 6), w - tw / 2 - 6);
      const ty = hoverL.pos.y - 10;
      ctx.fillRect(tx - tw / 2 - 4, ty - 12, tw + 8, 16);
      ctx.fillStyle = '#F1F5F9';
      ctx.fillText(label, tx, ty);
    }
  }

  // 当前节点（mini 视图）：金色圈定。
  if (current && current.depth > 0) {
    ctx.strokeStyle = '#FDE68A';
    ctx.lineWidth = 1.5;
    ctx.beginPath();
    ctx.arc(current.pos.x, current.pos.y, current.size + 3.5, 0, Math.PI * 2);
    ctx.stroke();
  }
}

function background(ctx: CanvasRenderingContext2D, w: number, h: number): void {
  const g = ctx.createRadialGradient(w / 2, h / 2, 0, w / 2, h / 2, Math.max(w, h) * 0.75);
  g.addColorStop(0, '#101728');
  g.addColorStop(1, '#070B14');
  ctx.fillStyle = g;
  ctx.fillRect(0, 0, w, h);
  // 背景小星（确定性撒点，不参与交互）。
  for (let i = 0; i < 130; i++) {
    const rx = hash(`bg${i}x`) * w;
    const ry = hash(`bg${i}y`) * h;
    const r = 0.4 + hash(`bg${i}r`) * 1.1;
    ctx.fillStyle = `rgba(226,232,240,${0.18 + hash(`bg${i}a`) * 0.4})`;
    ctx.beginPath();
    ctx.arc(rx, ry, r, 0, Math.PI * 2);
    ctx.fill();
  }
}

function drawModuleStar(ctx: CanvasRenderingContext2D, l: Laid, w: number, h: number): void {
  const { x, y } = l.pos;
  const r = Math.max(7, Math.min(w, h) * 0.018);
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
}

function drawDot(ctx: CanvasRenderingContext2D, l: Laid): void {
  ctx.fillStyle = KIND_COLORS[l.node.kind] ?? '#CBD5E1';
  ctx.globalAlpha = l.depth >= 2 ? 0.65 : 0.9;
  ctx.beginPath();
  ctx.arc(l.pos.x, l.pos.y, l.size, 0, Math.PI * 2);
  ctx.fill();
  ctx.globalAlpha = 1;
}

// ── 交互：最近邻命中 + 悬停标签 + 点击导航（真实 SSR 路由） ───────────
function bindPointer(): void {
  if (!state) return;
  const { cv, mode } = state;
  const near = (ev: PointerEvent): Laid | null => {
    if (!state) return null;
    const rect = cv.getBoundingClientRect();
    const x = ev.clientX - rect.left;
    const y = ev.clientY - rect.top;
    let best: Laid | null = null;
    let bestD = mode === 'mini' ? 14 : 18;
    for (const l of state.view.values()) {
      const d = Math.hypot(l.pos.x - x, l.pos.y - y);
      if (d < bestD) {
        bestD = d;
        best = l;
      }
    }
    return best;
  };
  cv.addEventListener('pointermove', (ev) => {
    const l = near(ev);
    cv.style.cursor = l ? 'pointer' : 'default';
    if (l && l.depth > 0) cv.title = `${l.node.title} — ${l.node.summary}`;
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

// ── 右栏邻接/左栏星球列表悬停 → canvas 同步高亮 ──────────────────────
function wireHoverSync(): void {
  if (!state) return;
  const { cv } = state;
  document.querySelectorAll<HTMLAnchorElement>('[data-star-id]').forEach((a) => {
    a.addEventListener('mouseenter', () => {
      if (state) {
        state.hover = a.dataset.starId ?? null;
        redraw();
      }
    });
    a.addEventListener('mouseleave', () => {
      if (state && state.hover) {
        state.hover = null;
        redraw();
      }
    });
  });
  bindPointer();
}

// ── 移动端抽屉：总览 / 关联 按钮（设计 §窄屏） ────────────────────────
function wireDockButtons(): void {
  document.querySelectorAll<HTMLButtonElement>('.star-dock-btn').forEach((btn) => {
    const target = document.getElementById(btn.dataset.dock ?? '');
    if (!target) return;
    btn.addEventListener('click', () => {
      const open = target.classList.toggle('open');
      btn.setAttribute('aria-expanded', String(open));
    });
  });
  document.querySelectorAll<HTMLButtonElement>('.star-adj-close').forEach((btn) => {
    btn.addEventListener('click', () => {
      btn.closest('.star-right')?.classList.remove('open');
      document.querySelectorAll<HTMLButtonElement>('.star-dock-btn').forEach((b) =>
        b.setAttribute('aria-expanded', 'false'),
      );
    });
  });
}

export {};
