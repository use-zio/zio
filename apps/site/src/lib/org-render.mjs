// Org-mode → HTML rendering for the site corpus (uniorg unified pipeline).
//
// The corpus files are plain org: #+TITLE/#+DESCRIPTION/#+ORDER keywords for
// metadata, standard headings/lists/tables, and `#+BEGIN_SRC zio` blocks that
// render as <pre data-zio-block> — the interactive editor/runner attaches to
// that marker client-side (scripts/zio-blocks.ts).
//
// Relative links inside org files are repository links: links into the
// site's own content pages become site routes, everything else points at
// the repository on GitHub — the docs corpus (design/book/blog/plan) is
// internal and no longer rendered as site routes (same contract as the md
// pipeline's repository-links.mjs, applied here because the org pipeline
// never had it).

import { fileURLToPath } from 'node:url';
import { unified } from 'unified';
import uniorgParse from 'uniorg-parse';
import uniorg2hast from 'uniorg-rehype';
import rehypeStringify from 'rehype-stringify';
import { visit } from 'unist-util-visit';

// github-style slugs must keep CJK; drop punctuation, join with '-', dedupe
// across the page via a shared seen-set. slugOf is the pure per-heading part;
// the md→org converter reuses it so cross-file anchors land on the ids that
// rehypeZioDoc actually emits.
export function slugOf(text) {
  let slug = text
    .trim()
    .toLowerCase()
    .replace(/[~`!@#$%^&*()+=[\]{}|\\:;"'<>,.?/]/g, '')
    .replace(/\s+/g, '-');
  return slug === '' ? 'section' : slug;
}

function makeSlugger() {
  const seen = new Map();
  return (text) => {
    const slug = slugOf(text);
    const n = seen.get(slug) ?? 0;
    seen.set(slug, n + 1);
    return n === 0 ? slug : `${slug}-${n}`;
  };
}

// Repository root: apps/site/src/lib → four levels up. Kept in sync with
// repository-links.mjs, which resolves md links the same way.
const repositoryRoot = fileURLToPath(new URL('../../../../', import.meta.url));

function toPosix(p) {
  return p.split('\\').join('/');
}

// Resolve a relative href against the org file's repo-relative directory and
// map it to a site route or a GitHub source URL. Returns null for URLs the
// caller must leave untouched (absolute, scheme, fragment-only).
function repositoryLink(href, fileDir) {
  // org 惯例的 [[file:...]]：剥掉前缀后按同一套规则处理。file:/绝对路径
  // 直接是站内路径；file:// 外链（真 URL scheme）保持跳过。
  if (/^file:(?!\/\/)/i.test(href)) {
    href = href.slice(5);
    if (href.startsWith('/')) return href;
  }
  if (/^(?:[a-z][a-z\d+.-]*:|\/|#)/i.test(href)) return null;
  const [, target, suffix = ''] = href.match(/^([^?#]*)([\?#].*)?$/) ?? [];
  if (!target) return null;
  let decoded;
  try {
    decoded = decodeURIComponent(target);
  } catch {
    decoded = target;
  }
  const baseParts = fileDir ? fileDir.split('/').filter(Boolean) : [];
  const parts = [...baseParts];
  for (const seg of decoded.split('/')) {
    if (seg === '' || seg === '.') continue;
    if (seg === '..') parts.pop();
    else parts.push(seg);
  }
  if (parts.length === 0) return null;
  const path = parts.join('/');
  const content = path.match(/^apps\/site\/content\/(.+)\.org$/);
  if (content) return `/${content[1]}/${suffix}`;
  const githubPath = encodeURI(path);
  return `https://github.com/use-zio/zio/blob/main/${githubPath}${suffix}`;
}

// rehype transform: rewrite relative <a href>s, then everything else happens
// in rehypeZioDoc (heading ids, zio blocks, table wrapper).
function rehypeRepositoryLinks({ fileDir }) {
  return (tree) => {
    if (!fileDir) return;
    visit(tree, 'element', (node) => {
      if (node.tagName !== 'a' || typeof node.properties?.href !== 'string') return;
      const mapped = repositoryLink(node.properties.href, fileDir);
      if (mapped) node.properties.href = mapped;
    });
  };
}

// Wrap tables in .table-wrap so wide tables scroll instead of overflowing
// their column — done here at build time, not client-side.
function rehypeWrapTables() {
  return (tree) => {
    const walk = (node) => {
      if (!node || !Array.isArray(node.children)) return;
      node.children = node.children.flatMap((child) => {
        if (child?.type === 'element' && child.tagName === 'table') {
          return [{ type: 'element', tagName: 'div', properties: { className: ['table-wrap'] }, children: [child] }];
        }
        walk(child);
        return [child];
      });
    };
    walk(tree);
  };
}

// Runs after uniorg2hast: tags zio source blocks for the client runner and
// assigns heading ids while collecting the table of contents.
function rehypeZioDoc({ headings }) {
  return (tree) => {
    const slug = makeSlugger();
    visit(tree, 'element', (node) => {
      const tag = node.tagName;
      if (/^h[1-6]$/.test(tag)) {
        // Page template owns the h1 (front-matter title): org level-1
        // headlines shift down one level so `*` renders as h2.
        const depth = Math.min(6, Number(tag[1]) + 1);
        node.tagName = `h${depth}`;
        const text = textOf(node);
        if (text === '') return;
        node.properties = node.properties ?? {};
        node.properties.id = slug(text);
        headings.push({ depth, text, id: node.properties.id });
        return;
      }
      if (tag !== 'pre') return;
      const code = node.children?.find((c) => c.type === 'element' && c.tagName === 'code');
      if (!code) return;
      // uniorg-rehype 把 src-block 的 hProperties 同时透给 pre 与内层 code；
      // 标记只留在 pre 上（运行器按 pre.closest 查询，code 上是冗余噪声）。
      delete code.properties?.['data-zio-no-exec'];
      const classes = code.properties?.className ?? [];
      const lang = classes.map((c) => String(c).replace(/^language-/, '')).find(Boolean);
      if (!lang) return;
      node.properties = node.properties ?? {};
      node.properties['data-language'] = lang;
      if (['zio', 'lisp', 'clojure'].includes(lang)) {
        node.properties['data-zio-block'] = '';
      }
    });
  };
}

// Org babel 头部参数（uniorg 把 src-block 的参数串原样放在 `parameters`）里
// 只挑出 `:eval`：`:eval no` / `:eval never` 是作者标记「此块不求值」，转成
// `data-zio-no-exec` 交站点运行器跳过（doc-execution.ts 与 zio-blocks.ts 均
// 遵守该属性，此前一直没有生产者）；`:eval never-export`（Org 语义：求值但不
// 导出结果）在这里约定为「已发布站点中的静态代码块」——浏览器会话跑不了该块
// （如文件模块需要文件宿主），但 CLI 契约 runner（org_syntax_contract.rs 的
// header_eval_disabled 只认 never/no）仍实跑它；其余参数（:results/:session/…）
// 不进页面。
function paramValue(parameters, name) {
  const tokens = String(parameters ?? '').split(/\s+/).filter(Boolean);
  for (let i = 0; i < tokens.length; i++) {
    if (tokens[i] !== `:${name}`) continue;
    const next = tokens[i + 1];
    return next && !next.startsWith(':') ? next : '';
  }
  return null;
}

function markEvalNoBlocks() {
  return (tree) => {
    visit(tree, 'src-block', (node) => {
      const value = paramValue(node.parameters, 'eval');
      if (value !== 'no' && value !== 'never' && value !== 'never-export') return;
      node.data = {
        ...(node.data ?? {}),
        hProperties: {
          ...(node.data?.hProperties ?? {}),
          'data-zio-no-exec': '',
        },
      };
    });
  };
}

function textOf(node) {
  let out = '';
  visit(node, (child) => {
    if (child.type === 'text') out += child.value;
    if (child.type === 'element' && child.tagName === 'br') out += ' ';
  });
  return out;
}

// ── CJK 邻接的 org verbatim 补刀 ─────────────────────────────────────
// uniorg 严格跟随 org 边界规则，把 CJK 字符视作 word constituent，于是
// 语料里「；=let= 建立」「中文=标记=相邻」这类紧贴 CJK 的 =xxx= 不会被
// 转换，页面上逐字泄漏 = 号（org 原生行为对 CJK 写作同样如此）。
// 两条修法都在 hast 层、与 uniorg 自身产物同形状：
//   1) 文本节点：把 CJK 邻接的 =xxx= 补转成 <code.inline-verbatim>；
//   2) uniorg 偶发把「=a]=（=b」跨段并成一个 verbatim，残留内部
//      「=…(含 CJK)…=」时按对拆回 code / 原文 / code 三段。
// 规则：内容跨行 / 相邻 == 不算；内容允许含单个 =（=argc=n= 这类）。
// 接受条件（三选一）：内容含 CJK 汉字、开口 = 紧贴 CJK 字符/标点、
// 闭口 = 后紧贴 CJK 字符/标点 —— 纯 ASCII 的 x=3，y=4 不误伤。
// pre/code（代码块与 verbatim 内容）内部一律不再做文本补转。
const CJK_IDEOGRAPH = /[\u3400-\u4dbf\u4e00-\u9fff]/;
const CJK_CHAR = /[\u3000-\u303f\uff01-\uff5e\u2018\u2019\u201c\u201d\u3400-\u4dbf\u4e00-\u9fff]/;

function verbatimCodeEl(value) {
  return {
    type: 'element',
    tagName: 'code',
    properties: { className: ['inline-verbatim'] },
    children: [{ type: 'text', value }],
  };
}

// 拆 inline-verbatim 内残留的跨段 =…= 对；无残留时返回 [el] 原样。
function respanVerbatim(el) {
  const kids = el.children ?? [];
  if (!(kids.length === 1 && kids[0].type === 'text')) return [el];
  const value = kids[0].value;
  const m = value.match(/^(.+?)=([^=\n]*[\u3000-\u303f\uff01-\uff5e\u2018-\u201d\u3400-\u4dbf\u4e00-\u9fff][^=\n]*)=([^=].*)$/);
  if (!m) return [el];
  return [
    ...respanVerbatim(verbatimCodeEl(m[1])),
    { type: 'text', value: m[2] },
    ...respanVerbatim(verbatimCodeEl(m[3])),
  ];
}

function splitCJKVerbatim(value) {
  const pieces = [];
  let last = 0;
  // 闭口 = 必须后跟边界（空白 / CJK 字符或标点 / 行尾）——与 org 的 post
  // 边界规则一致，=argc>=n=） 才会取 n 后那个 = 收口而不是提前截断。
  const re = /=((?:[^=\n=]|=(?![=\n]))*?)=(?=$|[\s\u3000-\u303f\uff01-\uff5e\u2018-\u201d\u3400-\u4dbf\u4e00-\u9fff])/g;
  for (let m; (m = re.exec(value)) !== null; re.lastIndex = m.index + m[0].length) {
    const pre = m.index > 0 ? value[m.index - 1] : '';
    const post = value[m.index + m[0].length] ?? '';
    const content = m[1];
    if (!content || pre === '=' || post === '=') continue;
    if (!CJK_IDEOGRAPH.test(content) && !CJK_CHAR.test(pre) && !CJK_CHAR.test(post)) continue;
    if (last < m.index) pieces.push({ type: 'text', value: value.slice(last, m.index) });
    pieces.push(verbatimCodeEl(content));
    last = m.index + m[0].length;
  }
  if (pieces.length === 0) return null;
  if (last < value.length) pieces.push({ type: 'text', value: value.slice(last) });
  return pieces;
}

function rehypeCJKVerbatim() {
  return (tree) => {
    const walk = (node, inCode) => {
      const next = [];
      for (const child of node.children ?? []) {
        if (child.type === 'text' && !inCode) {
          const pieces = splitCJKVerbatim(child.value);
          if (pieces) {
            next.push(...pieces);
            continue;
          }
        }
        if (child.type === 'element') {
          const isVerbatim = child.tagName === 'code'
            && (child.properties?.className ?? []).includes('inline-verbatim');
          if (!inCode && isVerbatim) {
            const pieces = respanVerbatim(child);
            if (pieces.length > 1) {
              next.push(...pieces);
              continue;
            }
          }
          walk(child, inCode || child.tagName === 'pre' || child.tagName === 'code');
        }
        next.push(child);
      }
      node.children = next;
    };
    walk(tree, false);
  };
}

// Metadata keywords arrive as orgast 'keyword' nodes; these are pulled
// out before conversion so they never leak into the page body. PARENT/
// CATEGORY/SUMMARY/RELATED carry the language-map graph structure (consumed
// by build-map-graph.mjs before render). MODULE/PREREQUISITE/RELATED/CONTRAST/
// FUNCTIONS place a site page in the star graph (consumed by
// build-star-graph.mjs via the raw `meta` returned here). Everything else
// (notably #+HTML:, used for literal anchors in adrs) stays for uniorg.
const metaKeys = new Set([
  'TITLE', 'DESCRIPTION', 'ORDER', 'PARENT', 'CATEGORY', 'SUMMARY', 'RELATED',
  'MODULE', 'PREREQUISITE', 'CONTRAST', 'FUNCTIONS',
]);

export function renderOrg(source, { filePath } = {}) {
  const meta = {};
  const body = source.replace(/^#\+([A-Z-]+):\s*(.*)$/gm, (line, key, value) => {
    if (!metaKeys.has(key.toUpperCase())) return line;
    meta[key.toUpperCase()] = value.trim();
    return '';
  });

  const fileDir = filePath
    ? toPosix(filePath.startsWith(repositoryRoot) ? filePath.slice(repositoryRoot.length) : filePath)
        .replace(/[^/]+$/, '')
    : '';

  const headings = [];
  const file = unified()
    .use(uniorgParse)
    .use(markEvalNoBlocks)
    .use(uniorg2hast)
    .use(rehypeCJKVerbatim)
    .use(rehypeRepositoryLinks, { fileDir })
    .use(rehypeZioDoc, { headings })
    .use(rehypeWrapTables)
    .use(rehypeStringify);

  const html = String(file.processSync(body));
  return {
    html,
    title: meta.TITLE ?? '未命名',
    description: meta.DESCRIPTION ?? '',
    order: Number(meta.ORDER ?? 0) || 0,
    headings,
    // 原始头部关键字（TITLE/DESCRIPTION/ORDER 之外的归属与关系声明）。
    meta,
  };
}
