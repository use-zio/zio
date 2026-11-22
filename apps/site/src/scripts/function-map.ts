// 函数地图页脚本（原 functions.astro 内联脚本抽取；视图切换/搜索/列表渲染在本地完成，
// 图谱为手写 canvas 力导向增强层）。数据客户端 fetch /data/symbols.json。
    // 数据 URL 与引擎 URL 一样带构建戳,避免陈旧符号表。
    const bust = document.querySelector('.fm-page')?.dataset.commit ?? 'dev';
    const DATA_URL = `/data/symbols.json?v=${bust}`;

    interface SymbolEntry {
      name: string; kind: string; origin?: string; doc?: string | null;
      params?: string[] | null; rest?: string | null;
      examples?: (string | { text?: string; source?: string | null })[];
      source?: { name?: string; line?: number } | null; module?: string | null;
      category?: string | null;
    }

    type FmGraphHandle = import('./function-graph').FmGraphHandle;
    type GraphSelection = import('./function-graph').GraphSelection;
    import { symbolSlug, slugTable } from '../lib/symbol-slug.mjs';

    const SITE_BASE = '';
    // 详情页 slug 表:与 [name].astro 的 getStaticPaths 共用 slugTable 实现,
    // 链接才与生成页面一一对应。
    let slugLookup: Map<string, string> = new Map();

    const KIND_LABEL: Record<string, string> = {
      function: '函数', macro: '宏', native: 'Native',
      'special-form': '特殊形式', variable: '变量', class: '类',
    };

    function signature(s: SymbolEntry): string {
      const params = (s.params ?? []).join(' ');
      const rest = s.rest ? ` & ${s.rest}` : '';
      const inner = [params, rest].filter(Boolean).join(' ');
      return inner ? `(${s.name} ${inner})` : `(${s.name})`;
    }

    // 列表卡片与图谱详情面板共用同一套填充逻辑(全部 textContent)。
    function fillCard(node: HTMLElement, s: SymbolEntry) {
      (node.querySelector('.fm-name') as HTMLElement).textContent = s.name;
      (node.querySelector('.fm-kind') as HTMLElement).textContent = KIND_LABEL[s.kind] ?? s.kind;
      (node.querySelector('.fm-origin') as HTMLElement).textContent = s.module ? `@${s.module}` : (s.origin ?? '');
      const sig = node.querySelector('.fm-signature') as HTMLElement;
      sig.textContent = signature(s);
      sig.hidden = !s.params?.length && !s.rest;
      const doc = node.querySelector('.fm-doc') as HTMLElement;
      doc.textContent = s.doc ?? '';
      doc.hidden = !s.doc;
      const wrap = node.querySelector('.fm-examples') as HTMLElement;
      for (const example of s.examples ?? []) {
        const pre = document.createElement('pre');
        pre.setAttribute('data-zio-block', '');
        pre.setAttribute('data-language', 'zio');
        const code = document.createElement('code');
        // 引擎导出的示例是 {source, text} 形状(旧导出曾是纯字符串),取 text。
        const exampleText =
          typeof example === 'string' ? example : ((example as { text?: string } | null)?.text ?? '');
        code.textContent = exampleText;
        pre.appendChild(code);
        wrap.appendChild(pre);
      }
      const src = node.querySelector('.fm-source') as HTMLElement;
      src.textContent = s.source?.name ? `${s.source.name}:${s.source.line}` : '';
      src.hidden = !s.source?.name;
      // 每个符号都有独立详情页;slug 表在 boot 时按同一实现构建。
      const link = node.querySelector('.fm-detail-link') as HTMLAnchorElement;
      const slug = slugLookup.get(s.name) ?? symbolSlug(s.name);
      link.href = `${SITE_BASE}/reference/functions/${slug}/`;
    }

    function render(list: HTMLElement, tpl: HTMLTemplateElement, items: SymbolEntry[]) {
      list.textContent = '';
      for (const s of items) {
        const node = tpl.content.firstElementChild!.cloneNode(true) as HTMLElement;
        fillCard(node, s);
        list.appendChild(node);
      }
      // 新插入的块交给全站增强器(编辑/运行/输出)。
      const w = window as { initZioBlocks?: () => void };
      w.initZioBlocks?.();
    }

    async function boot() {
      const list = document.getElementById('fm-list') as HTMLElement;
      const tpl = document.getElementById('fm-card') as HTMLTemplateElement;
      const search = document.getElementById('fm-search') as HTMLInputElement;
      const count = document.getElementById('fm-count') as HTMLElement;
      const graphRoot = document.getElementById('fm-graph') as HTMLElement;
      const canvasEl = document.getElementById('fm-canvas') as HTMLCanvasElement;
      const tipEl = document.getElementById('fm-tip') as HTMLElement;
      const detail = document.getElementById('fm-detail') as HTMLElement;
      const segBtns = Array.from(document.querySelectorAll<HTMLButtonElement>('.fm-seg-btn'));
      let symbols: SymbolEntry[] = [];
      try {
        const res = await fetch(DATA_URL);
        symbols = (await res.json()) as SymbolEntry[];
      } catch {
        list.textContent = '符号数据加载失败；请刷新重试。';
        return;
      }
      symbols.sort((a, b) => a.name.localeCompare(b.name));
      slugLookup = slugTable(symbols.map((s) => s.name));

      let kind = 'all';
      let view: 'list' | 'graph' = 'list';
      let graph: FmGraphHandle | null = null;
      const chips = Array.from(document.querySelectorAll<HTMLButtonElement>('.fm-chip'));

      // 图谱节点点击 → 详情面板。成员复用列表卡片模板;hub 显示成员名索引。
      const renderDetail = (sel: GraphSelection | null) => {
        detail.textContent = '';
        detail.hidden = !sel;
        if (!sel) return;
        const close = document.createElement('button');
        close.type = 'button';
        close.className = 'fm-detail-close';
        close.setAttribute('aria-label', '关闭详情');
        close.textContent = '×';
        close.addEventListener('click', () => graph?.clearSelection());
        detail.appendChild(close);
        if (sel.type === 'symbol' && sel.symbol) {
          const card = tpl.content.firstElementChild!.cloneNode(true) as HTMLElement;
          fillCard(card, sel.symbol);
          detail.appendChild(card);
        } else if (sel.type === 'hub' && sel.hub) {
          const h3 = document.createElement('h3');
          h3.className = 'fm-detail-hub';
          h3.textContent = sel.hub.label;
          const meta = document.createElement('p');
          meta.className = 'fm-detail-hub-count';
          meta.textContent = `${sel.hub.members.length} 个符号 · 点名称查看签名与示例`;
          const names = document.createElement('div');
          names.className = 'fm-detail-names';
          for (const s of sel.hub.members) {
            const b = document.createElement('button');
            b.type = 'button';
            b.className = 'fm-detail-name';
            b.textContent = s.name;
            b.addEventListener('click', () => graph?.selectSymbol(s.name));
            names.appendChild(b);
          }
          detail.append(h3, meta, names);
        }
        const w = window as { initZioBlocks?: () => void };
        w.initZioBlocks?.();
      };

      const setView = (v: 'list' | 'graph') => {
        if (view === v) return;
        view = v;
        for (const b of segBtns) b.setAttribute('aria-pressed', String((b.dataset.view ?? 'list') === v));
        list.hidden = v !== 'list';
        graphRoot.hidden = v !== 'graph';
        if (v === 'graph') {
          if (!graph) {
            // 惰性加载:默认的列表视图不下载图谱代码。
            import('./function-graph').then(({ createFunctionGraph }) => {
              graph = createFunctionGraph({ canvas: canvasEl, tooltip: tipEl, symbols, onSelect: renderDetail });
              graph.setActive(true);
              graph.setFilter(search.value.trim(), kind);
            });
          } else {
            graph.setActive(true);
            graph.setFilter(search.value.trim(), kind);
          }
        } else {
          graph?.setActive(false);
        }
      };
      for (const b of segBtns) {
        b.addEventListener('click', () => setView(b.dataset.view === 'graph' ? 'graph' : 'list'));
      }

      const apply = () => {
        const q = search.value.trim().toLowerCase();
        const items = symbols.filter((s) => {
          if (kind !== 'all' && s.kind !== kind) return false;
          if (!q) return true;
          return s.name.toLowerCase().includes(q) || (s.doc ?? '').toLowerCase().includes(q);
        });
        count.textContent = `${items.length} / ${symbols.length}`;
        // 两视图共享搜索与 kind chips:列表走过滤,图谱走聚光高亮。
        if (view === 'list') render(list, tpl, items);
        else graph?.setFilter(search.value.trim(), kind);
        // 全站增强器已在初载时处理过旧块;这里移除的块随 DOM 丢弃即可。
      };
      search.addEventListener('input', apply);
      for (const chip of chips) {
        chip.addEventListener('click', () => {
          kind = chip.dataset.kind ?? 'all';
          for (const c of chips) c.setAttribute('aria-pressed', String(c === chip));
          apply();
        });
      }
      apply();
    }

    // initZioBlocks 从 zio-blocks.ts 导出后经 window 挂载(Base.astro)。
    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', boot, { once: true });
    } else {
      boot();
    }
  