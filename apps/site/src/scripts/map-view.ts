// 语言地图页脚本：Cytoscape + dagre 横向
// 层次布局，数据 /data/map-graph.json（data-commit 缓存击穿），节点详情内嵌。
    import cytoscape from 'cytoscape';
    import dagre from 'cytoscape-dagre';

    const bust = document.querySelector('.map-page')?.dataset.commit ?? 'dev';
    const DATA_URL = `/data/map-graph.json?v=${bust}`;
    const SITE_BASE = '';

    const CATEGORY_COLOR: Record<string, string> = {
      root: '#f8fafc',
      semantics: '#22d3ee',
      data: '#4ade80',
      execution: '#fbbf24',
      capability: '#fb7185',
      modules: '#a78bfa',
      interop: '#60a5fa',
      evolution: '#2dd4bf',
      delivery: '#94a3b8',
    };
    const CATEGORY_LABEL: Record<string, string> = {
      root: '语言', semantics: '核心语义', data: '类型与数据', execution: '执行与内存',
      capability: '能力与边界', modules: '模块与包', interop: '互操作',
      evolution: '查询与演化', delivery: '生态与交付',
    };

    interface MapNode {
      id: string; title: string; parent?: string | null; category: string;
      status?: string | null;
      summary?: string | null; order: number; html: string;
    }
    interface MapEdge { from: string; to: string; kind: 'tree' | 'related'; }

    cytoscape.use(dagre);

    async function boot() {
      const stage = document.getElementById('map-stage')!;
      const canvas = document.getElementById('map-canvas') as HTMLCanvasElement;
      const tip = document.getElementById('map-tip')!;
      const detail = document.getElementById('map-detail')!;
      const search = document.getElementById('map-search') as HTMLInputElement;

      const res = await fetch(DATA_URL);
      if (!res.ok) { stage.textContent = '地图数据加载失败；请刷新重试。'; return; }
      const graph = (await res.json()) as { nodes: MapNode[]; edges: MapEdge[] };
      const byId = new Map(graph.nodes.map((n) => [n.id, n]));

      const cy = cytoscape({
        container: stage,
        elements: [
          ...graph.nodes.map((n) => ({
            data: {
              id: n.id,
              label: n.title,
              category: n.category,
              summary: n.summary ?? '',
            },
          })),
          ...graph.edges.map((e, i) => ({
            data: {
              id: `e${i}`,
              source: e.from,
              target: e.to,
              kind: e.kind,
            },
          })),
        ],
        style: [
          {
            selector: 'node',
            style: {
              label: 'data(label)',
              'background-color': (ele: any) => CATEGORY_COLOR[ele.data('category')] ?? '#94a3b8',
              color: '#e2e8f0',
              'text-valign': 'bottom',
              'text-margin-y': 7,
              'font-size': 11,
              'font-family': 'system-ui, sans-serif',
              width: (ele: any) => (ele.data('category') === 'root' ? 46 : 16),
              height: (ele: any) => (ele.data('category') === 'root' ? 46 : 16),
              'border-width': 1,
              'border-color': 'rgba(255,255,255,.35)',
            },
          } as any,
          {
            selector: 'edge[kind = "tree"]',
            style: {
              width: 1.6,
              'line-color': 'rgba(148,163,184,.55)',
              'curve-style': 'bezier',
              'target-arrow-shape': 'triangle',
              'arrow-scale': 0.9,
              'target-arrow-color': 'rgba(148,163,184,.55)',
            },
          } as any,
          {
            selector: 'edge[kind = "related"]',
            style: {
              width: 1,
              'line-style': 'dashed',
              'line-color': 'rgba(34,211,238,.4)',
              'curve-style': 'bezier',
            },
          } as any,
          { selector: 'node.dim, edge.dim', style: { opacity: 0.22 } } as any,
          {
            selector: 'node.hl',
            style: {
              'border-width': 2.5,
              'border-color': '#fff',
              'font-size': 13,
              'font-weight': 600,
            },
          } as any,
        ],
        layout: {
          name: 'dagre',
          rankDir: 'LR',
          nodeSep: 22,
          rankSep: 90,
          edgeSep: 8,
          padding: 24,
          animate: false,
        } as any,
        wheelSensitivity: 0.25,
        minZoom: 0.15,
        maxZoom: 2.5,
      });

      // ── 详情面板 ──
      const openDetail = (node: MapNode) => {
        detail.textContent = '';
        detail.hidden = false;
        const close = document.createElement('button');
        close.type = 'button';
        close.className = 'map-detail-close';
        close.setAttribute('aria-label', '关闭详情');
        close.textContent = '×';
        close.addEventListener('click', () => { detail.hidden = true; });
        detail.appendChild(close);

        const h2 = document.createElement('h2');
        h2.textContent = node.title;
        const cat = document.createElement('p');
        cat.className = 'map-cat';
        const catLabel = CATEGORY_LABEL[node.category] ?? node.category;
        cat.textContent = catLabel
          + (node.status ? ` · ${node.status}` : '')
          + (byId.get(node.parent ?? '') ? ` · ← ${byId.get(node.parent!)!.title}` : '');
        const summary = document.createElement('p');
        summary.className = 'map-summary';
        summary.textContent = node.summary ?? '';
        const body = document.createElement('div');
        body.className = 'prose';
        body.innerHTML = node.html;
        detail.append(h2, cat, summary, body);
        detail.scrollTop = 0;
      };

      cy.on('tap', 'node', (event) => {
        const node = byId.get(event.target.id());
        if (node) {
          openDetail(node);
          history.replaceState(null, '', `#node=${node.id}`);
        }
      });
      cy.on('mouseover', 'node', (event) => {
        const n = byId.get(event.target.id());
        if (!n) return;
        tip.innerHTML = `<strong>${n.title}</strong>${n.summary ?? ''}`;
        tip.hidden = false;
        const rect = stage.getBoundingClientRect();
        const pos = event.renderedPosition;
        tip.style.left = `${Math.min(pos.x + 14, rect.width - 310)}px`;
        tip.style.top = `${Math.min(pos.y + 14, rect.height - 90)}px`;
      });
      cy.on('mouseout', 'node', () => { tip.hidden = true; });

      // ── 搜索：命中高亮，未命中变暗，Esc 清除 ──
      const applySearch = (q: string) => {
        const query = q.trim().toLowerCase();
        if (!query) {
          cy.elements().removeClass('dim hl');
          return;
        }
        for (const n of graph.nodes) {
          const ele = cy.getElementById(n.id);
          const hit = n.title.toLowerCase().includes(query)
            || (n.summary ?? '').toLowerCase().includes(query);
          ele.toggleClass('hl', hit);
          ele.toggleClass('dim', !hit);
        }
        cy.edges().addClass('dim');
        const first = cy.nodes('.hl');
        if (first.length > 0) cy.fit(first.union(first.neighborhood()), 80);
      };
      search.addEventListener('input', () => applySearch(search.value));
      document.addEventListener('keydown', (event) => {
        if (event.key !== 'Escape') return;
        detail.hidden = true;
        search.value = '';
        applySearch('');
      });

      // hash 深链：#node=<id> 直达并打开详情
      const openFromHash = () => {
        const match = window.location.hash.match(/^#node=(.+)$/);
        if (!match) return;
        const node = byId.get(decodeURIComponent(match[1]));
        if (!node) return;
        const ele = cy.getElementById(node.id);
        cy.elements().removeClass('hl dim');
        ele.addClass('hl');
        cy.center(ele);
        openDetail(node);
      };
      window.addEventListener('hashchange', openFromHash);
      openFromHash();
      if (!window.location.hash) cy.fit(undefined, 40);
    }

    if (document.readyState === 'loading') {
      document.addEventListener('DOMContentLoaded', boot, { once: true });
    } else {
      boot();
    }
  