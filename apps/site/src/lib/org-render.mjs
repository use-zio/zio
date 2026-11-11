// Org-mode → HTML rendering for the site corpus (uniorg unified pipeline).
//
// The corpus files are plain org: #+TITLE/#+DESCRIPTION/#+ORDER keywords for
// metadata, standard headings/lists/tables, and `#+BEGIN_SRC zio` blocks that
// render as <pre data-zio-block> — the interactive editor/runner attaches to
// that marker client-side (scripts/zio-blocks.ts).

import { unified } from 'unified';
import uniorgParse from 'uniorg-parse';
import uniorg2hast from 'uniorg-rehype';
import rehypeStringify from 'rehype-stringify';
import { visit } from 'unist-util-visit';

// github-style slugs must keep CJK; drop punctuation, join with '-', dedupe
// across the page via a shared seen-set.
function makeSlugger() {
  const seen = new Map();
  return (text) => {
    let slug = text
      .trim()
      .toLowerCase()
      .replace(/[~`!@#$%^&*()+=[\]{}|\\:;"'<>,.?/]/g, '')
      .replace(/\s+/g, '-');
    if (slug === '') slug = 'section';
    const n = seen.get(slug) ?? 0;
    seen.set(slug, n + 1);
    return n === 0 ? slug : `${slug}-${n}`;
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

function textOf(node) {
  let out = '';
  visit(node, (child) => {
    if (child.type === 'text') out += child.value;
    if (child.type === 'element' && child.tagName === 'br') out += ' ';
  });
  return out;
}

export function renderOrg(source) {
  // Metadata keywords arrive as orgast 'keyword' nodes; pull them out before
  // conversion so they never leak into the page body.
  const meta = {};
  const body = source.replace(/^#\+([A-Z-]+):\s*(.*)$/gm, (_, key, value) => {
    meta[key.toUpperCase()] = value.trim();
    return '';
  });

  const headings = [];
  const file = unified()
    .use(uniorgParse)
    .use(uniorg2hast)
    .use(rehypeZioDoc, { headings })
    .use(rehypeStringify);

  const html = String(file.processSync(body));
  return {
    html,
    title: meta.TITLE ?? '未命名',
    description: meta.DESCRIPTION ?? '',
    order: Number(meta.ORDER ?? 0) || 0,
    headings,
  };
}
