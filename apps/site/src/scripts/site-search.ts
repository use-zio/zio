// site-search.ts — 顶栏全站搜索的即时结果。
//
// 索引 = /data/search-index.json（与 /search 结果页同一份构建期产物）。
// 无 JS、或索引拿不到时，顶栏搜索框仍是原生表单（GET /search）——这里是
// 渐进增强：输入即出前 8 条，↑↓ 选择，回车进选中项（没有选中项就照常
// 提交表单到完整结果页），Esc 收起。匹配规则与服务端 site--search-* 逐条
// 对应：关键词按空白切分、全部命中才算；标题 / 摘要 / id / 讲解的函数名
// 做不分大小写的子串匹配（中文没有分词，子串即可用）；标题命中 2 分、
// 其余 1 分，同分保持索引原序。

type Entry = {
  id: string;
  title: string;
  summary: string;
  kind: string;
  module?: string | null;
  route: string;
  keywords?: string;
};
type Index = { schema: number; entries: Entry[] };
type Hit = { entry: Entry; score: number; order: number };

const KIND_LABEL: Record<string, string> = {
  page: '页面',
  concept: '概念',
  experiment: '实验',
  module: '模块',
  tool: '工具',
  function: '函数',
  macro: '宏',
  native: 'native',
  'special-form': '特殊形式',
};
const LIMIT = 8;
const DEBOUNCE_MS = 120;

const form = document.querySelector<HTMLFormElement>('[data-site-search]');
const input = form?.querySelector<HTMLInputElement>('.nav-search-input') ?? null;
const panel = form?.querySelector<HTMLElement>('[data-site-search-results]') ?? null;
if (form && input && panel) wireSearch(form, input, panel);

function wireSearch(form: HTMLFormElement, input: HTMLInputElement, panel: HTMLElement): void {
  if (!panel.id) panel.id = 'siteSearchResults';
  panel.setAttribute('role', 'listbox');
  input.setAttribute('role', 'combobox');
  input.setAttribute('aria-autocomplete', 'listbox');
  input.setAttribute('aria-controls', panel.id);
  input.setAttribute('aria-expanded', 'false');

  // 结果页回填：顶栏搜索框反映当前查询（与页面上的大输入框同一值）。
  const here = window.location.pathname.replace(/\/$/, '');
  const current = new URLSearchParams(window.location.search).get('q');
  if (current && here === '/search') input.value = current;

  let index: Promise<Entry[]> | null = null;
  const folded = new Map<Entry, { title: string; text: string }>();
  let hits: Hit[] = [];
  let active = -1;
  let timer: number | null = null;

  function base(): string {
    return document.querySelector<HTMLMetaElement>('meta[name="zt-base"]')?.content ?? '/';
  }

  // 索引首次用到才取（与数据 URL 同一构建戳，不吃陈旧索引）；取不到按
  // 「没有即时结果」处理——表单照常可提交。
  function load(): Promise<Entry[]> {
    if (!index) {
      const commit = document.querySelector<HTMLMetaElement>('meta[name="zt-commit"]')?.content ?? 'dev';
      index = fetch(`${base()}data/search-index.json?v=${encodeURIComponent(commit)}`)
        .then((res) => (res.ok ? (res.json() as Promise<Index>) : Promise.reject(new Error(String(res.status)))))
        .then((data) => (Array.isArray(data?.entries) ? data.entries : []))
        .catch(() => [] as Entry[]);
    }
    return index;
  }

  function textOf(entry: Entry): { title: string; text: string } {
    let t = folded.get(entry);
    if (!t) {
      t = {
        title: entry.title.toLowerCase(),
        text: `${entry.summary} ${entry.id} ${entry.keywords ?? ''}`.toLowerCase(),
      };
      folded.set(entry, t);
    }
    return t;
  }

  // 全部命中才算；按分数降序，同分保持索引原序（sort 稳定）。
  function match(entries: Entry[], terms: string[]): Hit[] {
    const out: Hit[] = [];
    entries.forEach((entry, order) => {
      const t = textOf(entry);
      let score = 0;
      for (const term of terms) {
        const inTitle = t.title.includes(term);
        if (!inTitle && !t.text.includes(term)) return;
        score += inTitle ? 2 : 1;
      }
      out.push({ entry, score, order });
    });
    return out.sort((a, b) => b.score - a.score || a.order - b.order);
  }

  // 命中高亮：第一个命中的关键词包 <mark>。小写化改变长度时（个别
  // Unicode 字符）位置对不上，不高亮。
  function withMark(text: string, terms: string[]): Node {
    const low = text.toLowerCase();
    if (low.length !== text.length) return document.createTextNode(text);
    let at = -1;
    let len = 0;
    for (const term of terms) {
      const i = low.indexOf(term);
      if (term.length > 0 && i >= 0) {
        at = i;
        len = term.length;
        break;
      }
    }
    if (at < 0) return document.createTextNode(text);
    const frag = document.createDocumentFragment();
    frag.appendChild(document.createTextNode(text.slice(0, at)));
    const mark = document.createElement('mark');
    mark.textContent = text.slice(at, at + len);
    frag.appendChild(mark);
    frag.appendChild(document.createTextNode(text.slice(at + len)));
    return frag;
  }

  function close(): void {
    panel.hidden = true;
    panel.replaceChildren();
    hits = [];
    active = -1;
    input.setAttribute('aria-expanded', 'false');
    input.removeAttribute('aria-activedescendant');
  }

  function options(): HTMLElement[] {
    return Array.from(panel.querySelectorAll<HTMLElement>('.nav-search-result'));
  }

  function setActive(next: number): void {
    active = next;
    const opts = options();
    opts.forEach((el, i) => {
      const on = i === active;
      el.classList.toggle('is-active', on);
      el.setAttribute('aria-selected', String(on));
      if (on) el.scrollIntoView({ block: 'nearest' });
    });
    if (active >= 0 && opts[active]) input.setAttribute('aria-activedescendant', opts[active].id);
    else input.removeAttribute('aria-activedescendant');
  }

  function render(all: Hit[], terms: string[]): void {
    panel.replaceChildren();
    hits = all.slice(0, LIMIT);
    active = -1;
    if (hits.length === 0) {
      close();
      return;
    }
    hits.forEach(({ entry }, i) => {
      const a = document.createElement('a');
      a.className = 'nav-search-result';
      a.id = `${panel.id}-${i}`;
      a.href = entry.route;
      a.setAttribute('role', 'option');
      a.setAttribute('aria-selected', 'false');
      a.tabIndex = -1; // 浮层里的链接不进 Tab 序；键盘走 ↑↓ + 回车
      const kind = document.createElement('span');
      kind.className = 'nav-search-kind';
      kind.dataset.kind = entry.kind;
      kind.textContent = KIND_LABEL[entry.kind] ?? entry.kind;
      const title = document.createElement('span');
      title.className = 'nav-search-title';
      title.appendChild(withMark(entry.title, terms));
      const summary = document.createElement('span');
      summary.className = 'nav-search-summary';
      summary.appendChild(withMark(entry.summary, terms));
      a.append(kind, title, summary);
      // 指针悬停与键盘选择是同一个「活动项」状态。
      a.addEventListener('mouseenter', () => setActive(i));
      panel.appendChild(a);
    });
    const more = document.createElement('a');
    more.className = 'nav-search-more';
    more.href = `${base()}search?q=${encodeURIComponent(terms.join(' '))}`;
    more.textContent = all.length > LIMIT ? `查看全部 ${all.length} 条 →` : '打开完整结果页 →';
    more.tabIndex = -1;
    panel.appendChild(more);
    panel.hidden = false;
    input.setAttribute('aria-expanded', 'true');
  }

  function run(): void {
    const terms = input.value.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (terms.length === 0) {
      close();
      return;
    }
    load().then((entries) => render(match(entries, terms), terms));
  }

  function schedule(): void {
    if (timer !== null) window.clearTimeout(timer);
    timer = window.setTimeout(run, DEBOUNCE_MS);
  }

  input.addEventListener('input', schedule);
  input.addEventListener('focus', () => {
    if (input.value.trim()) schedule();
  });
  input.addEventListener('keydown', (ev) => {
    if (ev.key === 'Escape') {
      if (!panel.hidden) {
        ev.preventDefault();
        close();
      }
      return;
    }
    if (panel.hidden || hits.length === 0) return; // 没有浮层时回车照常提交表单
    if (ev.key === 'ArrowDown') {
      ev.preventDefault();
      setActive((active + 1) % hits.length);
    } else if (ev.key === 'ArrowUp') {
      ev.preventDefault();
      setActive((active - 1 + hits.length) % hits.length);
    } else if (ev.key === 'Enter' && active >= 0) {
      ev.preventDefault();
      window.location.assign(hits[active].entry.route);
    }
  });
  // 焦点离开搜索框（Tab 走到别处、点到外面）就收起。指针按在浮层里时
  // 不让焦点离开输入框——否则 mousedown 触发的收起会先于 click 把链接
  // 撤掉，点击就落空了。
  panel.addEventListener('mousedown', (ev) => ev.preventDefault());
  form.addEventListener('focusout', (ev) => {
    if (ev.relatedTarget instanceof Node && form.contains(ev.relatedTarget)) return;
    close();
  });
  form.addEventListener('submit', () => close());
}

export {};
