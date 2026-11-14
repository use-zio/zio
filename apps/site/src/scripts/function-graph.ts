/* 函数地图「图谱」视图:手写 canvas 力导向布局,零第三方依赖。
 *
 * 图模型:类别 hub + 成员的星型拓扑(成员只连自己的 hub,避免几百节点
 * 全互连)。归组:优先 category(注册域标签;旧版 symbols.json 可能缺失,
 * 必须容错),缺失时按 kind 回退:native→core、function→stdlib、
 * special-form、macro。
 *
 * 力学:hub-成员弹簧 + 网格分桶的库仑斥力(hub 电荷更高,负责簇间分离)
 * + 向心力;初始位置把 hub 放在同心环上、成员撒在各自 hub 附近的圆盘内。
 * 初始化同步预跑 ≤340 tick 后静止停帧;拖拽/改尺寸时才临时 re-heat 并用
 * requestAnimationFrame 节流,冷却后 rAF 不再空转。
 *
 * 性能护栏:成员 >500 时跳过模拟,退化为按类别分组的静态星区布局
 * (phyllotaxis 均匀撒点);prefers-reduced-motion 下拖拽只移动被拖节点、
 * 改尺寸不重排,不做任何邻居重排动画。
 *
 * 颜色:全部经 getComputedStyle 读取 zt 语义令牌(--accent-* / --ph-* /
 * --border-* / --bg-*),html[data-theme] 变化时由 MutationObserver 重读
 * 重绘。kind→令牌映射与 functions.astro 内的图例一一对应,改这里要同步改
 * 那边的 .fm-legend。
 *
 * 交互:hover 出 DOM 层 tooltip(纯 textContent,防注入);单击成员出详情
 * (回调交给页面渲染卡片),单击 hub 聚光该组;搜索命中即聚光;Esc 清除
 * 聚光;双击画布重排;拖拽单节点(拖动时钉住)。
 */

export interface GraphSymbol {
  name: string;
  kind: string;
  doc?: string | null;
  params?: string[] | null;
  rest?: string | null;
  examples?: string[];
  module?: string | null;
  origin?: string | null;
  source?: { name?: string; line?: number } | null;
  /** 注册域标签(tools/export-symbol-map.zio 导出;旧数据可能缺失)。 */
  category?: string | null;
}

export interface GraphSelection {
  type: 'symbol' | 'hub';
  symbol?: GraphSymbol;
  hub?: { key: string; label: string; members: GraphSymbol[] };
}

export interface FmGraphStats {
  nodes: number;
  edges: number;
  hubs: number;
  mode: 'force' | 'static';
  preheatMs: number;
  ticks: number;
}

export interface FmGraphHandle {
  /** 搜索/kind 过滤:命中成员聚光,其余降透明;空过滤恢复常态。 */
  setFilter(query: string, kind: string): void;
  /** 按名称选中符号(详情面板里的类别成员按钮走这里)。 */
  selectSymbol(name: string): void;
  clearSelection(): void;
  /** 视图可见性:仅图谱可见时响应 Esc。 */
  setActive(active: boolean): void;
  destroy(): void;
  readonly stats: FmGraphStats;
}

export interface FmGraphOptions {
  canvas: HTMLCanvasElement;
  tooltip: HTMLElement;
  symbols: GraphSymbol[];
  onSelect: (sel: GraphSelection | null) => void;
}

const TAU = Math.PI * 2;
const DPR_CAP = 2;
/** 成员超过此数:不跑模拟,静态星区布局。 */
const STATIC_NODE_LIMIT = 500;
const PREHEAT_MAX_TICKS = 340;
const ALPHA_STOP = 0.012;
const ALPHA_DECAY = 0.985;
const DAMPING = 0.6;
const SPRING_K = 0.09;
/** 库仑斥力基数(成员节点;hub 乘 HUB_CHARGE)。 */
const CHARGE = 1500;
const HUB_CHARGE = 5;
const GRAVITY_HUB = 0.03;
const GRAVITY_MEMBER = 0.005;
/** 斥力网格桶边长(px)。 */
const CELL = 32;
/** 斥力检查半径上限的平方(4 倍网格)。 */
const REPULSE_CUTOFF = (CELL * 4) ** 2;
const V_MAX = 14;

const REDUCED_MOTION =
  typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;

/** kind → 中文标签(tooltip 用)。 */
const KIND_LABEL: Record<string, string> = {
  function: '函数',
  macro: '宏',
  native: 'Native',
  'special-form': '特殊形式',
  variable: '变量',
  class: '类',
};

/** kind → 颜色令牌(与 functions.astro 的 .fm-legend 保持一致)。 */
const KIND_TOKEN: Record<string, string> = {
  function: '--accent-primary',
  native: '--ph-extract',
  'special-form': '--ph-check',
  macro: '--ph-exec',
};

/** 无 category 时的 kind → hub 名。 */
const KIND_HUB: Record<string, string> = {
  native: 'core',
  function: 'stdlib',
  'special-form': '特殊形式',
  macro: '宏',
};

/** 节点半径按 kind 区分:hub 大、函数中、特殊形式最小。 */
const KIND_RADIUS: Record<string, number> = {
  native: 4.2,
  function: 6,
  'special-form': 3.8,
  macro: 5.4,
};

interface Palette {
  accent: string;
  border: string;
  text: string;
  textSecondary: string;
  elevated: string;
  other: string;
  kinds: Record<string, string>;
}

function readPalette(): Palette {
  const cs = getComputedStyle(document.documentElement);
  const v = (token: string, fb: string) => (cs.getPropertyValue(token) || '').trim() || fb;
  const kinds: Record<string, string> = {};
  for (const [kind, token] of Object.entries(KIND_TOKEN)) kinds[kind] = v(token, '#8C99A9');
  return {
    accent: v('--accent-primary', '#315E91'),
    border: v('--border-default', '#DDE3EB'),
    text: v('--text-primary', '#202B38'),
    textSecondary: v('--text-secondary', '#647285'),
    elevated: v('--bg-elevated', '#FFFFFF'),
    other: v('--ph-other', '#8C99A9'),
    kinds,
  };
}

interface GNode {
  idx: number;
  hub: boolean;
  /** hub 分组键;成员存所属 hub 的键。 */
  key: string;
  /** hub 显示名;成员为符号名。 */
  label: string;
  kind: string;
  sym: GraphSymbol | null;
  /** hub 专有:成员节点。 */
  members: GNode[];
  /** 成员专有:所属 hub。 */
  hubRef: GNode | null;
  /** hub 专有:弹簧自然长度。 */
  restLen: number;
  r: number;
  x: number;
  y: number;
  vx: number;
  vy: number;
  /** 拖拽钉住坐标。 */
  fx: number | null;
  fy: number | null;
}

function signature(s: GraphSymbol): string {
  const params = (s.params ?? []).join(' ');
  const rest = s.rest ? ` & ${s.rest}` : '';
  const inner = [params, rest].filter(Boolean).join(' ');
  return inner ? `(${s.name} ${inner})` : `(${s.name})`;
}

const clamp = (v: number, lo: number, hi: number) => (v < lo ? lo : v > hi ? hi : v);

class FunctionGraph implements FmGraphHandle {
  readonly stats: FmGraphStats = { nodes: 0, edges: 0, hubs: 0, mode: 'force', preheatMs: 0, ticks: 0 };

  private canvas: HTMLCanvasElement;
  private tooltip: HTMLElement;
  private symbols: GraphSymbol[];
  private onSelect: (sel: GraphSelection | null) => void;

  private ctx: CanvasRenderingContext2D;
  private pal: Palette = readPalette();

  private hubs: GNode[] = [];
  private members: GNode[] = [];
  private nodes: GNode[] = [];

  private W = 0;
  private H = 0;
  private dpr = 1;
  private laidOut = false;
  private staticMode = false;

  private alpha = 0;
  private running = false;
  private active = false;

  private hovered: GNode | null = null;
  private selected: GNode | null = null;
  private focus: Set<GNode> | null = null;
  private dragNode: GNode | null = null;
  private downAt: { x: number; y: number } | null = null;

  private ro: ResizeObserver;
  private mo: MutationObserver;

  constructor(opts: FmGraphOptions) {
    this.canvas = opts.canvas;
    this.tooltip = opts.tooltip;
    this.symbols = opts.symbols;
    this.onSelect = opts.onSelect;
    const ctx = this.canvas.getContext('2d');
    if (!ctx) throw new Error('function-graph: canvas 2d context unavailable');
    this.ctx = ctx;

    this.build();
    this.staticMode = this.members.length > STATIC_NODE_LIMIT;
    this.stats.mode = this.staticMode ? 'static' : 'force';
    this.stats.nodes = this.nodes.length;
    this.stats.edges = this.members.length;
    this.stats.hubs = this.hubs.length;

    this.ro = new ResizeObserver(() => this.queueResize());
    this.ro.observe(this.canvas);
    // 主题切换(html[data-theme])→ 重读令牌并重绘。
    this.mo = new MutationObserver(() => {
      this.pal = readPalette();
      if (!this.running) this.draw();
    });
    this.mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });

    this.canvas.addEventListener('pointerdown', this.onDown);
    this.canvas.addEventListener('pointermove', this.onMove);
    this.canvas.addEventListener('pointerup', this.onUp);
    this.canvas.addEventListener('pointercancel', this.onUp);
    this.canvas.addEventListener('pointerleave', this.onLeave);
    this.canvas.addEventListener('dblclick', this.onDbl);
    // 触摸拖拽防页面滚动:pointer events 下浏览器仍可能把手势交给滚动,
    // CSS touch-action:none 为主,这里再加非 passive 的 preventDefault 兜底。
    this.canvas.addEventListener('touchmove', this.onTouchMove, { passive: false });
    window.addEventListener('keydown', this.onKey);

    this.applySize();
    this.seedAndRun();
    // 验证/性能观测用;不影响行为。
    console.info('[function-graph]', this.stats);
  }

  /* ── 图模型 ─────────────────────────────────────────── */

  private build() {
    const groups = new Map<string, { label: string; syms: GraphSymbol[] }>();
    for (const s of this.symbols) {
      const cat = (s.category ?? '').trim();
      const key = cat || KIND_HUB[s.kind] || s.kind || 'other';
      const label = cat || KIND_HUB[s.kind] || s.kind || 'other';
      let g = groups.get(key);
      if (!g) {
        g = { label, syms: [] };
        groups.set(key, g);
      }
      g.syms.push(s);
    }
    // 大组放环上前位,视觉更稳。
    const sorted = [...groups.entries()].sort((a, b) => b[1].syms.length - a[1].syms.length);
    let idx = 0;
    for (const [key, g] of sorted) {
      const hub: GNode = {
        idx: idx++,
        hub: true,
        key,
        label: g.label,
        kind: 'hub',
        sym: null,
        members: [],
        hubRef: null,
        restLen: 0,
        r: clamp(8 + Math.sqrt(g.syms.length) * 1.05, 11, 24),
        x: 0,
        y: 0,
        vx: 0,
        vy: 0,
        fx: null,
        fy: null,
      };
      for (const s of g.syms) {
        const m: GNode = {
          idx: idx++,
          hub: false,
          key,
          label: s.name,
          kind: s.kind,
          sym: s,
          members: [],
          hubRef: hub,
          restLen: 0,
          r: KIND_RADIUS[s.kind] ?? 5,
          x: 0,
          y: 0,
          vx: 0,
          vy: 0,
          fx: null,
          fy: null,
        };
        hub.members.push(m);
        this.members.push(m);
      }
      this.hubs.push(hub);
    }
    this.nodes = [...this.hubs, ...this.members];
  }

  /* ── 布局 ───────────────────────────────────────────── */

  /** 力导向初始位:hub 同心环,成员撒在各自 hub 的圆盘内。 */
  private layoutSeed() {
    const { W, H } = this;
    const cx = W / 2;
    const cy = H / 2;
    // 画布小时收紧弹簧长度,保证移动端也放得下。
    const fit = clamp(Math.min(W, H) / 760, 0.58, 1.12);
    const ringR = Math.min(W, H) * (this.hubs.length > 8 ? 0.38 : 0.34);
    this.hubs.forEach((h, i) => {
      const a = -Math.PI / 2 + (i * TAU) / this.hubs.length;
      h.x = cx + Math.cos(a) * ringR;
      h.y = cy + Math.sin(a) * ringR;
      h.vx = 0;
      h.vy = 0;
      h.fx = null;
      h.fy = null;
      h.restLen = (52 + 6.8 * Math.sqrt(h.members.length)) * fit;
      const n = Math.max(1, h.members.length);
      for (let j = 0; j < h.members.length; j++) {
        const m = h.members[j];
        const rr = h.restLen * Math.sqrt((j + 0.5) / n) * 0.9;
        const ma = Math.random() * TAU;
        m.x = h.x + Math.cos(ma) * rr;
        m.y = h.y + Math.sin(ma) * rr;
        m.vx = 0;
        m.vy = 0;
        m.fx = null;
        m.fy = null;
      }
    });
    this.confine();
  }

  /** 静态星区布局(>500 节点):phyllotaxis 均匀撒点,确定无随机。 */
  private layoutStaticSeed() {
    const { W, H } = this;
    const cx = W / 2;
    const cy = H / 2;
    const fit = clamp(Math.min(W, H) / 760, 0.5, 1.1);
    const ringR = Math.min(W, H) * (this.hubs.length > 8 ? 0.38 : 0.34);
    this.hubs.forEach((h, i) => {
      const a = -Math.PI / 2 + (i * TAU) / this.hubs.length;
      h.x = cx + Math.cos(a) * ringR;
      h.y = cy + Math.sin(a) * ringR;
      h.restLen = (52 + 6.8 * Math.sqrt(h.members.length)) * fit;
      const n = Math.max(1, h.members.length);
      for (let j = 0; j < h.members.length; j++) {
        const m = h.members[j];
        const rr = h.restLen * Math.sqrt((j + 0.6) / n);
        const ma = j * 2.39996323 + i * 0.77;
        m.x = h.x + Math.cos(ma) * rr;
        m.y = h.y + Math.sin(ma) * rr;
      }
    });
    this.confine();
  }

  private confine() {
    for (const n of this.nodes) {
      n.x = clamp(n.x, n.r + 2, Math.max(n.r + 2, this.W - n.r - 2));
      n.y = clamp(n.y, n.r + 2, Math.max(n.r + 2, this.H - n.r - 2));
    }
  }

  /** 双击重排/初始化:重撒点并预跑到静止(同步,毫秒级)。 */
  private seedAndRun() {
    if (this.W < 40 || this.H < 40) return; // 尺寸未就绪,等 ResizeObserver
    if (this.staticMode) {
      this.layoutStaticSeed();
      this.laidOut = true;
      this.draw();
      return;
    }
    this.layoutSeed();
    this.laidOut = true;
    this.preheat();
    this.draw();
  }

  /* ── 模拟 ───────────────────────────────────────────── */

  /** 初始化预跑:同步执行到冷却,之后画面静止(无空转 rAF)。 */
  private preheat() {
    const t0 = performance.now();
    let t = 0;
    let idle = 0;
    this.alpha = 1;
    for (; t < PREHEAT_MAX_TICKS; t++) {
      const disp = this.tick();
      if (disp < 0.15) {
        if (++idle >= 6) break;
      } else {
        idle = 0;
      }
      this.alpha *= ALPHA_DECAY;
      if (this.alpha < ALPHA_STOP) break;
    }
    this.stats.ticks = t;
    this.stats.preheatMs = Math.round(performance.now() - t0);
    this.alpha = 0;
  }

  /** 单步:弹簧 + 斥力 + 向心力 + 积分;返回最大位移用于早停。 */
  private tick(): number {
    const { W, H, alpha } = this;
    const cx = W / 2;
    const cy = H / 2;

    // 1) hub-成员弹簧(星型拓扑,成员只连自己的 hub)。
    for (const h of this.hubs) {
      const L = h.restLen || 80;
      for (const m of h.members) {
        const dx = m.x - h.x;
        const dy = m.y - h.y;
        const d = Math.sqrt(dx * dx + dy * dy) || 0.01;
        const f = ((d - L) / d) * SPRING_K * alpha;
        const fx = dx * f;
        const fy = dy * f;
        m.vx -= fx;
        m.vy -= fy;
        // hub 质量大,只吃 1/4 反作用力。
        h.vx += fx * 0.25;
        h.vy += fy * 0.25;
      }
    }

    // 2) 库仑斥力:32px 网格分桶,只查 3×3 邻域,均摊 O(n)。
    const grid = new Map<number, GNode[]>();
    for (const n of this.nodes) {
      const k = ((n.x / CELL) | 0) * 4096 + ((n.y / CELL) | 0);
      const cell = grid.get(k);
      if (cell) cell.push(n);
      else grid.set(k, [n]);
    }
    for (const a of this.nodes) {
      const gx = (a.x / CELL) | 0;
      const gy = (a.y / CELL) | 0;
      for (let ox = -1; ox <= 1; ox++) {
        for (let oy = -1; oy <= 1; oy++) {
          const cell = grid.get((gx + ox) * 4096 + (gy + oy));
          if (!cell) continue;
          for (const b of cell) {
            if (b.idx <= a.idx) continue; // 每对只算一次
            let dx = b.x - a.x;
            let dy = b.y - a.y;
            let d2 = dx * dx + dy * dy;
            if (d2 > REPULSE_CUTOFF) continue;
            if (d2 < 1) {
              // 完全重叠:随机抖开。
              dx = Math.random() - 0.5;
              dy = Math.random() - 0.5;
              d2 = dx * dx + dy * dy || 0.01;
            }
            const d = Math.sqrt(d2);
            const charge = a.hub || b.hub ? CHARGE * HUB_CHARGE : CHARGE;
            const f = Math.min(charge / Math.max(d2, 90), 30) * alpha;
            const ux = dx / d;
            const uy = dy / d;
            a.vx -= ux * f;
            a.vy -= uy * f;
            b.vx += ux * f;
            b.vy += uy * f;
          }
        }
      }
    }

    // 3) 向心力(hub 强、成员弱,成员主要靠弹簧挂在 hub 上)。
    for (const n of this.nodes) {
      const g = n.hub ? GRAVITY_HUB : GRAVITY_MEMBER;
      n.vx += (cx - n.x) * g * alpha;
      n.vy += (cy - n.y) * g * alpha;
    }

    // 4) 积分 + 边界回弹。
    let maxD = 0;
    for (const n of this.nodes) {
      if (n.fx != null) {
        n.x = n.fx;
        n.y = n.fy ?? n.y;
        n.vx = 0;
        n.vy = 0;
        continue;
      }
      n.vx *= DAMPING;
      n.vy *= DAMPING;
      const v = Math.sqrt(n.vx * n.vx + n.vy * n.vy);
      if (v > V_MAX) {
        n.vx *= V_MAX / v;
        n.vy *= V_MAX / v;
      }
      n.x += n.vx;
      n.y += n.vy;
      const pad = n.r + 4;
      if (n.x < pad) {
        n.x = pad;
        n.vx = Math.abs(n.vx) * 0.4;
      } else if (n.x > W - pad) {
        n.x = W - pad;
        n.vx = -Math.abs(n.vx) * 0.4;
      }
      if (n.y < pad) {
        n.y = pad;
        n.vy = Math.abs(n.vy) * 0.4;
      } else if (n.y > H - pad) {
        n.y = H - pad;
        n.vy = -Math.abs(n.vy) * 0.4;
      }
      const d = Math.abs(n.vx) + Math.abs(n.vy);
      if (d > maxD) maxD = d;
    }
    return maxD;
  }

  /* ── rAF 节流:只在活跃期跑帧,冷却即停 ──────────────── */

  private frame = () => {
    if (this.dragNode) this.alpha = Math.max(this.alpha, 0.3);
    this.tick();
    this.alpha *= 0.965;
    if (this.alpha < ALPHA_STOP && !this.dragNode) {
      this.alpha = 0;
      this.running = false;
      this.draw();
      return; // 停帧:静止后 rAF 不空转
    }
    requestAnimationFrame(this.frame);
  };

  /** 临时 re-heat(拖拽/改尺寸);reduced-motion 下只重绘不重排。 */
  private reheat(min: number) {
    if (this.staticMode || REDUCED_MOTION) {
      this.draw();
      return;
    }
    this.alpha = Math.max(this.alpha, min);
    // 先同步出一帧再进 rAF 循环:后台标签的 rAF 可能被节流甚至暂停,
    // 保证任何状态变化都至少落一帧,画面不会停在空白。
    this.draw();
    if (!this.running) {
      this.running = true;
      requestAnimationFrame(this.frame);
    }
  }

  /* ── 绘制 ───────────────────────────────────────────── */

  private draw() {
    const { ctx, W, H, dpr, pal } = this;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, W, H);
    const focus = this.focus;

    // 边:hub → 成员,细灰;聚光时命中边用强调色。
    ctx.lineWidth = 1;
    for (const h of this.hubs) {
      for (const m of h.members) {
        let a = 0.35;
        let color = pal.border;
        if (focus) {
          const on = focus.has(h) && focus.has(m);
          a = on ? 0.5 : 0.05;
          color = on ? pal.accent : pal.border;
        }
        ctx.globalAlpha = a;
        ctx.strokeStyle = color;
        ctx.beginPath();
        ctx.moveTo(h.x, h.y);
        ctx.lineTo(m.x, m.y);
        ctx.stroke();
      }
    }

    // 成员节点:半径按 kind,颜色按 kind 令牌。
    for (const m of this.members) {
      ctx.globalAlpha = this.nodeAlpha(m);
      ctx.beginPath();
      ctx.arc(m.x, m.y, m.r, 0, TAU);
      ctx.fillStyle = pal.kinds[m.kind] ?? pal.other;
      ctx.fill();
      if (m === this.selected || m === this.hovered) this.ring(m, m === this.selected);
    }

    // hub:大节点 + 描边 + 标签(标签画在最后,带底色描边保证可读)。
    ctx.textAlign = 'center';
    ctx.textBaseline = 'top';
    ctx.font = '600 11px ui-sans-serif, system-ui, -apple-system, sans-serif';
    for (const h of this.hubs) {
      const a = this.nodeAlpha(h);
      ctx.globalAlpha = a;
      ctx.beginPath();
      ctx.arc(h.x, h.y, h.r, 0, TAU);
      ctx.fillStyle = pal.elevated;
      ctx.fill();
      ctx.lineWidth = 2;
      ctx.strokeStyle = pal.accent;
      ctx.stroke();
      if (h === this.selected || h === this.hovered) this.ring(h, h === this.selected);
      const label = `${h.label} · ${h.members.length}`;
      const ly = h.y + h.r + 6;
      ctx.globalAlpha = Math.min(1, a + 0.3);
      ctx.lineWidth = 3;
      ctx.strokeStyle = pal.elevated;
      ctx.strokeText(label, h.x, ly);
      ctx.fillStyle = pal.textSecondary;
      ctx.fillText(label, h.x, ly);
    }
    ctx.globalAlpha = 1;
  }

  private ring(n: GNode, selected: boolean) {
    const { ctx, pal } = this;
    ctx.globalAlpha = 1;
    ctx.beginPath();
    ctx.arc(n.x, n.y, n.r + (selected ? 3.5 : 2.5), 0, TAU);
    ctx.lineWidth = selected ? 2 : 1.5;
    ctx.strokeStyle = selected ? pal.accent : pal.textSecondary;
    ctx.stroke();
  }

  private nodeAlpha(n: GNode): number {
    const focus = this.focus;
    if (!focus) return 1;
    if (focus.has(n)) return 1;
    return n.hub ? 0.5 : 0.12;
  }

  /* ── 指针交互 ───────────────────────────────────────── */

  private pos(e: PointerEvent) {
    const rect = this.canvas.getBoundingClientRect();
    return { x: e.clientX - rect.left, y: e.clientY - rect.top };
  }

  private hit(x: number, y: number): GNode | null {
    let best: GNode | null = null;
    let bestDepth = Infinity;
    for (const n of this.nodes) {
      const dx = x - n.x;
      const dy = y - n.y;
      const d = Math.sqrt(dx * dx + dy * dy);
      if (d <= n.r + 5 && d - n.r < bestDepth) {
        bestDepth = d - n.r;
        best = n;
      }
    }
    return best;
  }

  private onDown = (e: PointerEvent) => {
    if (e.pointerType === 'mouse' && e.button !== 0) return;
    const p = this.pos(e);
    const n = this.hit(p.x, p.y);
    this.downAt = p;
    if (!n) return;
    this.dragNode = n;
    n.fx = n.x;
    n.fy = n.y;
    try {
      this.canvas.setPointerCapture(e.pointerId);
    } catch {
      /* 指针已释放则忽略 */
    }
    this.canvas.style.cursor = 'grabbing';
    this.reheat(0.3);
  };

  private onMove = (e: PointerEvent) => {
    const p = this.pos(e);
    if (this.dragNode) {
      const n = this.dragNode;
      n.fx = clamp(p.x, n.r + 2, Math.max(n.r + 2, this.W - n.r - 2));
      n.fy = clamp(p.y, n.r + 2, Math.max(n.r + 2, this.H - n.r - 2));
      this.showTip(n, p);
      if (this.staticMode || REDUCED_MOTION) this.draw();
      else this.reheat(0.3);
      return;
    }
    const n = this.hit(p.x, p.y);
    if (n !== this.hovered) {
      this.hovered = n;
      this.canvas.style.cursor = n ? 'pointer' : 'default';
      if (!this.running) this.draw();
    }
    if (n) this.showTip(n, p);
    else this.hideTip();
  };

  private onUp = (e: PointerEvent) => {
    const start = this.downAt;
    this.downAt = null;
    const n = this.dragNode;
    this.dragNode = null;
    this.canvas.style.cursor = this.hovered ? 'pointer' : 'default';
    if (!n) {
      // 空白处单击:仅清除选中(聚光留给 Esc)。
      if (start) {
        const p = this.pos(e);
        if (Math.hypot(p.x - start.x, p.y - start.y) < 4 && this.selected) {
          this.selected = null;
          this.onSelect(null);
          if (!this.running) this.draw();
        }
      }
      return;
    }
    n.fx = null;
    n.fy = null;
    const p = this.pos(e);
    const moved = start ? Math.hypot(p.x - start.x, p.y - start.y) : 0;
    if (moved < 4) this.select(n);
    else this.reheat(0.35);
  };

  private onLeave = () => {
    this.hovered = null;
    this.hideTip();
    this.canvas.style.cursor = 'default';
    if (!this.running) this.draw();
  };

  private onTouchMove = (e: TouchEvent) => {
    if (this.dragNode) e.preventDefault();
  };

  private onDbl = () => {
    this.seedAndRun();
  };

  private onKey = (e: KeyboardEvent) => {
    if (!this.active || e.key !== 'Escape') return;
    if (this.focus) {
      this.focus = null;
      if (!this.running) this.draw();
    } else if (this.selected) {
      this.clearSelection();
    }
  };

  /* ── 选中 / 聚光 ────────────────────────────────────── */

  private select(n: GNode) {
    this.selected = n;
    this.hovered = null;
    this.hideTip();
    if (n.hub) {
      this.focus = new Set([n, ...n.members]);
      this.onSelect({
        type: 'hub',
        hub: { key: n.key, label: n.label, members: n.members.map((m) => m.sym!).filter(Boolean) },
      });
    } else {
      if (!this.focus?.has(n)) this.focus = new Set([n, n.hubRef!]);
      this.onSelect({ type: 'symbol', symbol: n.sym! });
    }
    if (!this.running) this.draw();
  }

  /* ── 对外 API ───────────────────────────────────────── */

  setFilter(query: string, kind: string) {
    const q = query.trim().toLowerCase();
    let focus: Set<GNode> | null = null;
    if (q || kind !== 'all') {
      focus = new Set();
      for (const m of this.members) {
        const s = m.sym!;
        const kindOk = kind === 'all' || s.kind === kind;
        const textOk = !q || s.name.toLowerCase().includes(q) || (s.doc ?? '').toLowerCase().includes(q);
        if (kindOk && textOk) {
          focus.add(m);
          focus.add(m.hubRef!);
        }
      }
      // 无命中时恢复常态,避免整屏降透明像坏了。
      if (focus.size === 0) focus = null;
    }
    this.focus = focus;
    if (!this.running) this.draw();
  }

  selectSymbol(name: string) {
    const m = this.members.find((n) => n.sym!.name === name);
    if (m) this.select(m);
  }

  clearSelection() {
    this.selected = null;
    this.onSelect(null);
    if (!this.running) this.draw();
  }

  setActive(active: boolean) {
    this.active = active;
    if (!active) {
      this.hideTip();
    } else {
      // 重新可见时校正一次尺寸:创建瞬间可能拿到过渡布局(隐藏态/字体
      // 未就绪),RO 又可能被后台标签延迟,这里保证进入视图即正确。
      this.applySize();
    }
  }

  /* ── tooltip(DOM 层,纯 textContent 防注入) ────────── */

  private showTip(n: GNode, p: { x: number; y: number }) {
    const tip = this.tooltip;
    tip.textContent = '';
    if (n.hub) {
      const title = document.createElement('strong');
      title.textContent = n.label;
      const sub = document.createElement('span');
      sub.className = 'fm-tip-sig';
      sub.textContent = `${n.members.length} 个符号 · 单击聚光成员`;
      tip.append(title, sub);
    } else {
      const s = n.sym!;
      const title = document.createElement('strong');
      title.textContent = s.name;
      const kindEl = document.createElement('span');
      kindEl.className = 'fm-tip-kind';
      const cat = (s.category ?? '').trim();
      kindEl.textContent = `${KIND_LABEL[s.kind] ?? s.kind}${cat ? ` · ${cat}` : ''}`;
      const sig = document.createElement('span');
      sig.className = 'fm-tip-sig';
      sig.textContent = signature(s);
      tip.append(title, kindEl, sig);
    }
    tip.hidden = false;
    const tw = tip.offsetWidth;
    const th = tip.offsetHeight;
    let left = p.x + 14;
    let top = p.y + 14;
    if (left + tw > this.W - 8) left = p.x - tw - 14;
    if (top + th > this.H - 8) top = p.y - th - 14;
    tip.style.left = `${Math.max(4, left)}px`;
    tip.style.top = `${Math.max(4, top)}px`;
  }

  private hideTip() {
    this.tooltip.hidden = true;
  }

  /* ── 尺寸 / 主题 ────────────────────────────────────── */

  private queueResize() {
    // RO 回调本就按帧合批且发生在绘制前,直接执行即可;
    // 不再包一层 rAF —— 后台/被遮挡标签的 rAF 可能长期停摆,
    // 那会让画布缓冲停留在旧尺寸。
    this.applySize();
  }

  private applySize() {
    const w = this.canvas.clientWidth;
    const h = this.canvas.clientHeight;
    if (w < 40 || h < 40) return;
    const dpr = Math.min(window.devicePixelRatio || 1, DPR_CAP);
    const oldW = this.W;
    const oldH = this.H;
    const sizeChanged = w !== oldW || h !== oldH;
    this.W = w;
    this.H = h;
    if (sizeChanged || dpr !== this.dpr) {
      this.dpr = dpr;
      this.canvas.width = Math.round(w * dpr);
      this.canvas.height = Math.round(h * dpr);
    }
    if (!this.laidOut) {
      this.seedAndRun();
      return;
    }
    if (!sizeChanged) {
      if (!this.running) this.draw();
      return;
    }
    if (this.staticMode) {
      this.layoutStaticSeed();
      this.draw();
      return;
    }
    // 保中心平移;面积变化剧烈时轻度 re-heat 让力重新收敛。
    const dx = (w - oldW) / 2;
    const dy = (h - oldH) / 2;
    for (const n of this.nodes) {
      n.x += dx;
      n.y += dy;
    }
    this.confine();
    if (!REDUCED_MOTION) {
      const ratio = (w * h) / Math.max(1, oldW * oldH);
      if (ratio < 0.62 || ratio > 1.6) {
        this.reheat(0.55);
        return;
      }
    }
    if (!this.running) this.draw();
  }

  destroy() {
    this.ro.disconnect();
    this.mo.disconnect();
    this.canvas.removeEventListener('pointerdown', this.onDown);
    this.canvas.removeEventListener('pointermove', this.onMove);
    this.canvas.removeEventListener('pointerup', this.onUp);
    this.canvas.removeEventListener('pointercancel', this.onUp);
    this.canvas.removeEventListener('pointerleave', this.onLeave);
    this.canvas.removeEventListener('dblclick', this.onDbl);
    this.canvas.removeEventListener('touchmove', this.onTouchMove);
    window.removeEventListener('keydown', this.onKey);
    this.running = false;
    this.hideTip();
  }
}

export function createFunctionGraph(opts: FmGraphOptions): FmGraphHandle {
  return new FunctionGraph(opts);
}
