// Markdown → org-mode migration tool for the docs corpus unification.
//
// Converts the old flat docs/*.md, book/*.md and blog/*.md into the unified
// docs/{design,manual,blog}/*.org layout, frontmatter included:
//   #+TITLE / #+DESCRIPTION (first paragraph, ≤120 chars) / #+ORDER
//
// Built on remark-parse + remark-gfm; the mdast→org serializer is written
// here. Design rule: be conservative — anything the serializer cannot
// express as org degrades to plain text (content kept, formatting dropped)
// and is reported, never silently lost.
//
// CJK safety: uniorg only parses inline markup (=..=, ~..~, *..*, /..=) when
// the marker borders are in its emphasisRegexpComponents sets; CJK
// ideographs and full-width punctuation are not, so spans touching CJK would
// leak their markers into the HTML. The serializer therefore knows the
// boundary character before/after every markup span and inserts U+200B
// zero-width spaces (explicitly supported by uniorg-parse as a markup
// border) wherever a marker would otherwise sit next to a non-border char.
//
// Links: corpus links are re-rooted to the new layout (README.md → index.org,
// .md → .org) and cross-file heading anchors are re-slugged with the site's
// org slugger (exported by org-render.mjs) so they keep working. Links to
// plan/ and to source files keep their repo-relative shape; the render-time
// repositoryLinks pass in org-render.mjs turns those into site routes or
// GitHub URLs.
//
// Run from apps/site:  bun scripts/md2org.mjs [--write]
// Or from repo root:   bun tools/md2org.mjs [--write]   (delegates here)
// Without --write it is read-only and only prints the conversion report.

import { readFileSync, writeFileSync, mkdirSync, readdirSync, existsSync } from 'node:fs';
import { dirname, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { unified } from 'unified';
import remarkParse from 'remark-parse';
import remarkGfm from 'remark-gfm';
import { slugOf, renderOrg } from '../src/lib/org-render.mjs';

const WRITE = process.argv.includes('--write');
const ROOT = fileURLToPath(new URL('../../..', import.meta.url));
const ZWSP = '\u200b';

// uniorg emphasisRegexpComponents: characters allowed directly before an
// opening marker / after a closing marker (line start/end are also fine).
// Everything else — CJK ideographs, full-width punctuation, stray markup
// characters — gets a ZWSP inserted on the other side of the marker.
const PRE_OK = /[\s\u200b\-–—('’“”{]/;
const POST_OK = /[\s\u200b\-–—.,:!?;'’”)}]/;
// CJK ideographs + full-width/CJK punctuation: characters that uniorg does
// not accept as markup borders.
const CJK_BOUND = /[\u2e80-\u9fff\uf900-\ufaff\ufe30-\ufe4f\uff00-\uffef]/;

// ---------------------------------------------------------------------------
// Section map: old directory → new layout, with the ordered reading order.
// ---------------------------------------------------------------------------
const SECTIONS = [
  {
    name: 'design',
    srcDir: 'docs',
    destDir: 'docs/design',
    entry: { from: 'README.md', to: 'index.org' },
    orders: {
      index: 0, 'language-map': 1, 'zio-architecture': 2, 'zos-spec': 3,
      'eval-pipeline': 4, 'ai-language-interaction': 5, 'libdoc-convention': 6,
      glossary: 7, adrs: 8,
    },
  },
  {
    name: 'manual',
    srcDir: 'book',
    destDir: 'docs/manual',
    entry: { from: 'README.md', to: 'index.org' },
    orders: { index: 0, 'syntax-reference': 1, 'language-reference': 2, 'sicp-guide': 3 },
  },
  {
    name: 'blog',
    srcDir: 'blog',
    destDir: 'docs/blog',
    entry: { from: 'INDEX.md', to: 'index.org' },
    orders: {
      index: 0, 'language-philosophy': 0, '01-hello-eval': 1, '02-two-worlds': 2,
      '03-explicit-state': 3, '04-zos-overview': 4, '05-compiler-vm-gc': 5,
      '06-restarts-help-harness-mcp': 6, '07-continuous-evolution': 7,
      '08-collective-intelligence': 8, 'continuous-evolution-design': 9,
      'collective-intelligence-design': 10,
    },
  },
];

const corpus = new Map(); // old abs md path → { newAbs, section }
for (const section of SECTIONS) {
  const srcRoot = join(ROOT, section.srcDir);
  const destRoot = join(ROOT, section.destDir);
  // The migration is one-shot: once the old trees are gone the map is empty
  // and the tool is a no-op (imported by tools/test-org-cjk.mjs).
  if (!existsSync(srcRoot)) continue;
  for (const name of readdirSync(srcRoot)) {
    if (!name.endsWith('.md')) continue;
    const base = name === section.entry.from ? section.entry.to : name.replace(/\.md$/, '.org');
    corpus.set(join(srcRoot, name), { newAbs: join(destRoot, base), section });
  }
}

function corpusTarget(oldAbs) {
  return corpus.get(oldAbs) ?? null;
}

// ---------------------------------------------------------------------------
// Heading index: github-style slugs of every source md heading, so links
// written as `file.md#anchor` can be re-slugged for the org renderer.
// ---------------------------------------------------------------------------
function githubSlug(text) {
  // Approximates github-slugger: lowercase, strip punctuation/symbols,
  // spaces → '-', dedupe with -N suffixes in document order.
  return text
    .trim()
    .toLowerCase()
    .replace(/[\p{P}\p{S}\p{Cf}]/gu, '')
    .replace(/[ \t]+/g, '-');
}

function plainText(node) {
  if (node.type === 'text' || node.type === 'inlineCode') return node.value;
  if (node.type === 'break') return ' ';
  return (node.children ?? []).map(plainText).join('');
}

const processor = unified().use(remarkParse).use(remarkGfm);

// Shared with tools/test-org-cjk.mjs, which drives the real serializer.
export const parseMd = (md) => processor.parse(md);

// headingIndex: old abs md path → [{ slug, text }] (deduped like GitHub)
const headingIndex = new Map();
for (const oldPath of corpus.keys()) {
  const tree = processor.parse(readFileSync(oldPath, 'utf8'));
  const seen = new Map();
  const headings = [];
  const walk = (node) => {
    if (node.type === 'heading') {
      const text = plainText(node).replace(/\s+/g, ' ').trim();
      const base = githubSlug(text);
      const n = seen.get(base) ?? 0;
      seen.set(base, n + 1);
      headings.push({ slug: n === 0 ? base : `${base}-${n}`, text });
    }
    (node.children ?? []).forEach(walk);
  };
  walk(tree);
  headingIndex.set(oldPath, headings);
}

// Remap a github anchor to the site's org slug for the same heading.
// Returns null when the anchor is not a heading slug (e.g. an ADR #+HTML
// anchor) and must be kept as written.
function remapAnchor(oldAbs, anchor) {
  const headings = headingIndex.get(oldAbs);
  const hit = headings?.find((h) => h.slug === anchor);
  if (!hit) return null;
  return slugOf(hit.text);
}

// ---------------------------------------------------------------------------
// Inline serialization with CJK-boundary-correct markup.
// ---------------------------------------------------------------------------
const linkWarnings = [];
const degradations = [];

function mapUrl(url, srcOld, srcNewDir) {
  if (/^(?:[a-z][a-z\d+.-]*:|\/)/i.test(url)) return url;
  if (url.startsWith('#')) {
    const newAnchor = remapAnchor(srcOld, url.slice(1));
    if (newAnchor === null) {
      linkWarnings.push(`anchor kept as-is (not a heading slug): ${url} in ${relative(ROOT, srcOld)}`);
      return url;
    }
    return `#${newAnchor}`;
  }
  const [, target, suffix = ''] = url.match(/^([^?#]*)([?#].*)?$/) ?? [];
  if (!target) return url;
  const oldAbs = resolve(dirname(srcOld), decodeURIComponent(target));
  const target_ = corpusTarget(oldAbs);
  const newAbs = target_ ? target_.newAbs : oldAbs; // plan/*.md, langs/, … keep repo-relative
  if (relative(ROOT, newAbs).startsWith('..')) {
    linkWarnings.push(`link escapes repository, kept raw: ${url} in ${relative(ROOT, srcOld)}`);
    return url;
  }
  const rel = relative(srcNewDir, newAbs).split(sep).join('/');
  if (!suffix) return rel;
  const [, mark, anchor = ''] = suffix.match(/^([?#])(.*)$/);
  if (mark === '?' || !anchor || !target_) return rel + suffix;
  const newAnchor = remapAnchor(oldAbs, anchor);
  if (newAnchor === null) {
    linkWarnings.push(`anchor kept as-is (not a heading slug): ${url} in ${relative(ROOT, srcOld)}`);
    return rel + suffix;
  }
  return `${rel}#${newAnchor}`;
}

// Token forms: {t:'text',v} {t:'code',v} {t:'span',marker,kids} {t:'link',url,kids}
function inlineTokens(children, srcOld, srcNewDir) {
  const tokens = [];
  for (const node of children ?? []) {
    switch (node.type) {
      case 'text':
        tokens.push({ t: 'text', v: node.value });
        break;
      case 'break':
        tokens.push({ t: 'text', v: ' ' });
        break;
      case 'inlineCode':
        tokens.push({ t: 'code', v: node.value });
        break;
      case 'strong':
        tokens.push({ t: 'span', marker: '*', kids: inlineTokens(node.children, srcOld, srcNewDir) });
        break;
      case 'emphasis':
        tokens.push({ t: 'span', marker: '/', kids: inlineTokens(node.children, srcOld, srcNewDir) });
        break;
      case 'link':
        tokens.push({ t: 'link', url: mapUrl(node.url, srcOld, srcNewDir), kids: inlineTokens(node.children, srcOld, srcNewDir) });
        break;
      case 'html':
        // Inline raw HTML has no org equivalent. Anchor pairs (<a id=…></a>)
        // are lifted to #+HTML: lines at the paragraph level; anything else
        // is dropped with a report entry.
        degradations.push(`inline html dropped in ${relative(ROOT, srcOld)}: ${(node.value ?? '').slice(0, 60)}`);
        break;
      default: {
        const text = plainText(node).replace(/\s+/g, ' ').trim();
        degradations.push(`${node.type} degraded to text in ${relative(ROOT, srcOld)}: ${text.slice(0, 60)}`);
        if (text) tokens.push({ t: 'text', v: text });
      }
    }
  }
  return tokens;
}

function firstCharOf(token) {
  if (!token) return '';
  if (token.t === 'link') return '[';
  const v = token.t === 'text' || token.t === 'code' ? token.v : null;
  if (v !== null) return v.trimStart()[0] ?? '';
  return token.marker; // span
}

// Flatten tokens into one org line. `last` is the character immediately
// before this content run ('' at line start) and drives ZWSP insertion:
// only spans know their markers, so only spans insert; trailing boundaries
// are decided against the next sibling, and when a span is the last token of
// its level the decision defers to the parent level.
function flatten(tokens, last, srcOld) {
  let out = '';
  const loc = relative(ROOT, srcOld);
  for (let i = 0; i < tokens.length; i++) {
    const tok = tokens[i];
    const next = firstCharOf(tokens[i + 1]);
    if (tok.t === 'text') {
      const v = tok.v.replace(/\n+/g, ' ');
      const repaired = repairLiteralBold(v, last, next, loc);
      if (repaired !== null) {
        out += repaired.text;
        last = repaired.last;
        continue;
      }
      if (v) {
        out += v;
        last = v.slice(-1);
      }
      continue;
    }
    if (tok.t === 'code') {
      const content = tok.v.replace(/\n+/g, ' ').trim();
      const delim = !content.includes('=') ? '=' : !content.includes('~') ? '~' : null;
      if (!content || delim === null) {
        degradations.push(`inline code degraded in ${loc}: ${content.slice(0, 40)}`);
        if (content) {
          out += content;
          last = content.slice(-1);
        }
        continue;
      }
      ({ text: out, last } = emitMarkup(delim, content, out, last, next));
      continue;
    }
    if (tok.t === 'span') {
      // org cannot nest same-char emphasis; md does it freely (strong inside
      // strong renders identically to strong), so unwrap same-marker spans.
      const unwrap = (kids) => kids.flatMap((k) => (k.t === 'span' && k.marker === tok.marker ? unwrap(k.kids) : [k]));
      const inner = flatten(unwrap(tok.kids), last, srcOld);
      const conflict = tok.marker === '*' ? inner.text.includes('*') : inner.text.includes('/');
      if (!inner.text.trim() || conflict) {
        degradations.push(`${tok.marker === '*' ? 'bold' : 'italic'} degraded in ${loc}: ${inner.text.slice(0, 40)}`);
        out += inner.text;
        last = inner.text.slice(-1) || last;
        continue;
      }
      ({ text: out, last } = emitMarkup(tok.marker, inner.text, out, last, next));
      continue;
    }
    if (tok.t === 'link') {
      if (tok.url.includes('[') || tok.url.includes(']')) {
        linkWarnings.push(`link url contains brackets, flattened to text in ${loc}: ${tok.url}`);
        const label = flatten(tok.kids, last, srcOld).text;
        out += `${label || tok.url} (${tok.url})`;
        last = ')';
        continue;
      }
      const label = flatten(tok.kids, last, srcOld).text;
      out += `[[${tok.url}][${label || tok.url}]]`;
      last = ']';
      continue;
    }
  }
  return { text: out, last };
}

// Emit one markup span with ZWSP borders: before the opening marker when the
// preceding char is not a legal org border, after the closing marker when the
// following char is not.
function emitMarkup(marker, content, out, last, next) {
  let s = out;
  if (last && !PRE_OK.test(last)) s += ZWSP;
  s += marker + content + marker;
  if (next && !POST_OK.test(next)) s += ZWSP;
  return { text: s, last: ZWSP };
}

// CommonMark leaves `**…**` as literal text when a full-width punctuation
// sits on a delimiter border (e.g. `…板型（适用时）**为单位` — the closing
// run is not right-flanking, so remark produced no strong node). The
// author's intent is bold, so re-emit those as real bold spans; org parses
// them fine once the usual ZWSP border treatment is applied. Only CJK /
// full-width borders are repaired; ASCII-context `**` stays literal, exactly
// like the md rendering. Returns null when nothing needed repairing.
function repairLiteralBold(v, last, next, loc) {
  if (!v.includes('**')) return null;
  const re = /\*\*([^*\n]+?)\*\*/g;
  let m;
  let any = false;
  let out = '';
  let pos = 0;
  let cursor = last;
  while ((m = re.exec(v)) !== null) {
    const before = m.index > 0 ? v[m.index - 1] : (cursor.slice(-1) ?? '');
    const after = m.index + m[0].length < v.length ? v[m.index + m[0].length] : next;
    if (!((before && CJK_BOUND.test(before)) || (after && CJK_BOUND.test(after)))) continue;
    any = true;
    out += v.slice(pos, m.index);
    cursor = out.slice(-1) || cursor;
    ({ text: out, last: cursor } = emitMarkup('*', m[1], out, cursor, after));
    pos = m.index + m[0].length;
  }
  if (!any) return null;
  out += v.slice(pos);
  return { text: out, last: out.slice(-1) || last };
}

function flattenInline(children, srcOld, srcNewDir, last = '') {
  return flatten(inlineTokens(children, srcOld, srcNewDir), last, srcOld).text;
}

export { flattenInline, serializeBlocks, inlineTokens, mapUrl, githubSlug, remapAnchor };

// ---------------------------------------------------------------------------
// Block serialization. Block-level pieces return arrays of lines; blocks are
// separated from each other by exactly one empty line.
// ---------------------------------------------------------------------------
function escapeSrcLine(line) {
  // org comma-escaping: source-block lines starting with * or #+ (or commas
  // before them) must be comma-prefixed so END_SRC detection stays exact.
  return /^,*(\*|#\+)/.test(line) ? `,${line}` : line;
}

function serializeBlocks(children, ctx) {
  const blocks = [];
  for (const node of children ?? []) {
    switch (node.type) {
      case 'heading': {
        if (node.depth === 1) {
          if (ctx.seenH1) degradations.push(`second h1 dropped (covered by #+TITLE) in ${relative(ROOT, ctx.srcOld)}`);
          ctx.seenH1 = true;
          break;
        }
        const level = Math.max(1, node.depth - 1);
        const text = flattenInline(node.children, ctx.srcOld, ctx.srcNewDir);
        blocks.push([`${'*'.repeat(level)} ${text}`]);
        break;
      }
      case 'paragraph': {
        // remark parses standalone `<a id="adr-001"></a>` lines as paragraphs
        // of two inline html nodes; lift them to #+HTML: keyword lines, which
        // uniorg-rehype exports as raw HTML so the anchors keep working.
        const kids = node.children ?? [];
        if (kids.length && kids.every((k) => k.type === 'html')) {
          const joined = kids.map((k) => k.value ?? '').join('').trim();
          const m = joined.match(/^<a id="([^"]+)">\s*<\/a>$/);
          if (m) {
            blocks.push([ctx.indent + `#+HTML: <a id="${m[1]}"></a>`]);
            break;
          }
        }
        const text = flattenInline(node.children, ctx.srcOld, ctx.srcNewDir);
        if (text.trim()) blocks.push([ctx.indent + text]);
        break;
      }
      case 'code': {
        const lang = (node.lang ?? '').trim();
        const open = lang ? `#+BEGIN_SRC ${lang}` : '#+BEGIN_EXAMPLE';
        const close = lang ? '#+END_SRC' : '#+END_EXAMPLE';
        const body = (node.value ?? '').replace(/\n$/, '').split('\n')
          .map((l) => ctx.indent + escapeSrcLine(l));
        blocks.push([ctx.indent + open, ...body, ctx.indent + close]);
        break;
      }
      case 'blockquote': {
        const inner = serializeBlocks(node.children, ctx);
        blocks.push([ctx.indent + '#+BEGIN_QUOTE', ...inner.flatMap((b) => b), ctx.indent + '#+END_QUOTE']);
        break;
      }
      case 'list':
        blocks.push(serializeList(node, ctx));
        break;
      case 'table':
        blocks.push(serializeTable(node, ctx));
        break;
      case 'thematicBreak':
        blocks.push([ctx.indent + '-----']);
        break;
      case 'html':
        blocks.push((node.value ?? '').trim().split('\n').map((l) => ctx.indent + `#+HTML: ${l.trim()}`));
        break;
      case 'footnoteDefinition':
        degradations.push(`footnoteDefinition degraded in ${relative(ROOT, ctx.srcOld)}`);
        break;
      default: {
        const text = plainText(node).replace(/\s+/g, ' ').trim();
        degradations.push(`${node.type} degraded to text in ${relative(ROOT, ctx.srcOld)}: ${text.slice(0, 60)}`);
        if (text) blocks.push([ctx.indent + text]);
      }
    }
  }
  return blocks.flatMap((b) => [...b, '']).slice(0, -1);
}

function serializeList(node, ctx) {
  const lines = [];
  let index = node.start ?? 1;
  for (const item of node.children) {
    const bullet = node.ordered ? `${index}. ` : '- ';
    const innerCtx = { ...ctx, indent: ctx.indent + ' '.repeat(bullet.length) };
    let first = true;
    for (const block of item.children) {
      if (block.type === 'list') {
        lines.push(...serializeList(block, innerCtx));
        first = false;
        continue;
      }
      if (block.type === 'paragraph') {
        const text = flattenInline(block.children, ctx.srcOld, ctx.srcNewDir);
        lines.push((first ? ctx.indent + bullet : innerCtx.indent) + text);
      } else {
        lines.push(...serializeBlocks([block], innerCtx));
      }
      first = false;
    }
    index++;
  }
  return lines;
}

function serializeTable(node, ctx) {
  const rows = node.children ?? [];
  const cellText = (cell) => flattenInline(cell.children ?? [], ctx.srcOld, ctx.srcNewDir).replace(/\|/g, '\\|');
  const rowLine = (row) => `| ${(row.children ?? []).map(cellText).join(' | ')} |`;
  const cols = Math.max(1, ...rows.map((r) => (r.children ?? []).length));
  const rule = `|${Array.from({ length: cols }, () => '---').join('+')}|`;
  const lines = [];
  rows.forEach((row, i) => {
    lines.push(rowLine(row));
    if (i === 0) lines.push(rule);
  });
  return lines;
}

// ---------------------------------------------------------------------------
// Per-file conversion.
// ---------------------------------------------------------------------------
function convertFile(srcOld, target) {
  const md = readFileSync(srcOld, 'utf8');
  const tree = processor.parse(md);
  const srcNewDir = dirname(target.newAbs);
  const ctx = { srcOld, srcNewDir, indent: '', seenH1: false };

  const h1 = (tree.children ?? []).find((n) => n.type === 'heading' && n.depth === 1);
  const title = h1 ? plainText(h1).replace(/\s+/g, ' ').trim() : '';
  if (!title) degradations.push(`no h1 title in ${relative(ROOT, srcOld)}`);

  const firstPara = (tree.children ?? []).find((n) => n.type === 'paragraph' && plainText(n).trim());
  const description = firstPara ? plainText(firstPara).replace(/\s+/g, ' ').trim().slice(0, 120) : '';

  const base = target.newAbs.replace(/\.org$/, '').split(sep).pop();
  const order = target.section.orders[base] ?? 0;

  const front = [`#+TITLE: ${title}`, `#+DESCRIPTION: ${description}`, `#+ORDER: ${order}`];
  const body = serializeBlocks(tree.children ?? [], ctx);
  const org = [...front, '', ...body].join('\n').replace(/\n{3,}/g, '\n\n') + '\n';
  return { org, title, description, order };
}

// ---------------------------------------------------------------------------
// Main: convert, then render each file back through the site pipeline and
// scan for leaked markup outside <pre> blocks.
// ---------------------------------------------------------------------------
function main() {
  const artifacts = [];
  const lines = [];
  for (const [srcOld, target] of corpus) {
    const { org } = convertFile(srcOld, target);
    if (WRITE) {
      mkdirSync(dirname(target.newAbs), { recursive: true });
      writeFileSync(target.newAbs, org);
    }
    const { html } = renderOrg(org, { filePath: target.newAbs });
    // <pre>/<code> content is verbatim (zio code, expected-output blocks);
    // markup there is content, not a leak.
    const outsidePre = html.replace(/<(pre|code)[\s\S]*?<\/\1>/g, '');
    for (const pat of ['#+', '[[', '**', '|---', '&lt;', '<a id=']) {
      if (outsidePre.includes(pat)) artifacts.push(`${relative(ROOT, target.newAbs)}: literal ${JSON.stringify(pat)} outside <pre>`);
    }
    lines.push(`${WRITE ? 'wrote' : 'dry'} ${relative(ROOT, target.newAbs)} (${org.split('\n').length} lines)`);
  }
  console.log(lines.join('\n'));
  if (linkWarnings.length) console.log(`\n-- link warnings (${linkWarnings.length}) --\n` + linkWarnings.join('\n'));
  if (degradations.length) console.log(`\n-- degradations (${degradations.length}) --\n` + degradations.join('\n'));
  if (artifacts.length) {
    console.log(`\n-- render-back artifacts (${artifacts.length}) --\n` + artifacts.join('\n'));
    process.exitCode = 1;
  } else {
    console.log('\nrender-back check: clean (no markup artifacts outside <pre>)');
  }
}

const isMain = Boolean(process.argv[1]) && import.meta.url === pathToFileURL(process.argv[1]).href;
if (isMain) main();
