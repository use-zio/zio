import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';

// Doc-comment convention (ADR-047; docs/design/libdoc-convention.org):
//   - Leading `;;` block at the top of a file = file doc (first line is the title).
//   - `;; ── Section ──…` banner lines start a section.
//   - A contiguous `;;` block directly above a top-level `(def…)` form
//     (no blank line between) is that symbol's doc. First line should be
//     "`name` — 摘要". The retired `;; doc:` spelling is stripped exactly
//     like a plain `;;` line — no semantic difference (fault tolerance on
//     this second parser; the runtime extractor is the authority).
//   - A `#+DOC_FORMAT:` header in the file doc declares the body format
//     (org|markdown, default org) and never leaks into rendered text;
//     the parsed value is exposed as the entry's `docFormat` field.
//   - Lines indented ≥2 spaces after a blank comment line render as a code block.
// Banner lines are section markers, never doc text; DOC_FORMAT headers are
// stripped wherever they appear.

const BANNER = /^;;\s*─+\s*(.+?)\s*─+\s*$/;
const DEFFORM = /^\((def|defn|defun|defmacro|defstruct|defprotocol|defentity|defclass|defgeneric|defmethod)\s+([^\s\][()]+)/;
const DOC_FORMAT = /^#\+DOC_FORMAT:(.*)$/;
// ADR-047: the declared body format. Anything else is stripped but ignored
// here — the runtime extractor reports unknown values as typed errors.
const DOC_FORMATS = new Set(['org', 'markdown']);

function stripComment(line) {
  return line
    .replace(/^;;\s*doc:\s?/, '')
    .replace(/^;;\s?/, '')
    .replace(/\s+$/, '');
}

/** The declared `#+DOC_FORMAT:` value of a comment line, or null. */
function docFormatValue(line) {
  const match = stripComment(line).trim().match(DOC_FORMAT);
  return match ? match[1].trim() : null;
}

function docToMarkdown(lines) {
  const out = [];
  let code = null;
  for (const raw of lines) {
    const text = stripComment(raw);
    const indent = text.length - text.trimStart().length;
    if (indent >= 2 && text.trim() !== '') {
      if (code === null) code = [];
      code.push(text.trimStart());
    } else {
      if (code !== null) {
        out.push('```clojure\n' + code.join('\n') + '\n```');
        code = null;
      }
      out.push(text.trim() === '' ? '' : text);
    }
  }
  if (code !== null) out.push('```clojure\n' + code.join('\n') + '\n```');
  return out.join('\n');
}

/** Parse one .zio file into { title, description, docFormat, sections: [{ title, symbols }] }. */
export function parseZioDoc(text) {
  const lines = text.split('\n');
  // File doc: contiguous ;; block from the first line.
  let i = 0;
  const header = [];
  while (i < lines.length && lines[i].startsWith(';;')) header.push(lines[i++]);
  const headerTitle =
    stripComment(header[0] ?? '').replace(/^─+\s*|\s*─+$/g, '').trim() || '未命名';
  const headerRest = header.slice(1).filter((l) => !BANNER.test(l));
  // File-level format default: the first `#+DOC_FORMAT:` header declaring a
  // known value wins; every header line is stripped from the file doc text.
  let fileFormat = null;
  const headerBody = headerRest.filter((l) => {
    const value = docFormatValue(l);
    if (value === null) return true;
    if (fileFormat === null && DOC_FORMATS.has(value)) fileFormat = value;
    return false;
  });

  const sections = [];
  let section = { title: '概览', symbols: [] };
  sections.push(section);
  let doc = [];
  let pendingFormat = null; // a DOC_FORMAT header on the block's first line
  let flushPending = false; // a blank line ended the doc block

  const takeDoc = () => {
    const taken = { lines: doc, format: pendingFormat };
    doc = [];
    pendingFormat = null;
    return taken;
  };

  for (; i < lines.length; i++) {
    const line = lines[i];
    const banner = line.match(BANNER);
    if (banner) {
      takeDoc();
      section = { title: banner[1].trim(), symbols: [] };
      sections.push(section);
      flushPending = false;
      continue;
    }
    if (line.startsWith(';;')) {
      if (flushPending) {
        doc = []; // separated by blank line → not this form's doc
        pendingFormat = null;
      }
      flushPending = false;
      const value = docFormatValue(line);
      if (value !== null) {
        // Format header: strip from the body; on the block's first line it
        // overrides the file default for the symbol that follows.
        if (doc.length === 0 && pendingFormat === null && DOC_FORMATS.has(value)) {
          pendingFormat = value;
        }
        continue;
      }
      doc.push(line);
      continue;
    }
    const form = line.match(DEFFORM);
    if (form !== null && line.startsWith('(')) {
      const { lines: d, format } = takeDoc();
      const argsMatch = line.match(/\[(.*?)\]/);
      section.symbols.push({
        name: form[2],
        kind: form[1],
        args: argsMatch ? argsMatch[1].trim() : '',
        doc: d.length ? docToMarkdown(d) : '',
        docFormat: format ?? fileFormat ?? 'org',
      });
      flushPending = false;
      continue;
    }
    if (line.trim() === '' || (!line.startsWith(' ') && line.trim() !== '')) {
      flushPending = doc.length > 0 || pendingFormat !== null;
    }
  }

  return {
    title: headerTitle,
    description: docToMarkdown(headerBody).trim(),
    docFormat: fileFormat ?? 'org',
    sections: sections.filter((s) => s.symbols.length > 0),
  };
}

function walkZio(dir, out = []) {
  for (const name of readdirSync(dir).sort()) {
    const p = join(dir, name);
    if (statSync(p).isDirectory()) walkZio(p, out);
    else if (name.endsWith('.zio')) out.push(p);
  }
  return out;
}

/**
 * Content-layer loader: parse doc comments out of the repo's Zio libraries
 * and expose one collection entry per file, rendered as markdown.
 *
 * `roots` is a list of `{ dir, prefix }` pairs: a prefix keeps ids stable
 * when a library lives outside `libs/` — the embedded stdlib source ships
 * inside the zio-core crate as its canonical home.
 */
export function zioLibDocs(roots) {
  return {
    name: 'zio-lib-docs',
    load: async ({ store, renderMarkdown, generateDigest }) => {
      for (const { dir, prefix } of roots) {
      for (const path of walkZio(dir)) {
        const rel = prefix + relative(dir, path);
        const parsed = parseZioDoc(readFileSync(path, 'utf8'));
        const id = rel.replace(/\.zio$/, '').replace(/\//g, '-');
        const symbols = parsed.sections.flatMap((s) =>
          s.symbols.map((x) => ({ name: x.name, kind: x.kind })),
        );
        const body = [
          parsed.description,
          ...parsed.sections.map(
            (s) =>
              `## ${s.title}\n\n` +
              s.symbols
                .map(
                  (sym) =>
                    `### \`${sym.name}\`\n\n` +
                    '<div data-zio-signature>\n\n```clojure\n' +
                    `(${sym.kind} ${sym.name}${sym.args ? ' [' + sym.args + ']' : ''} …)\n` +
                    '```\n\n</div>\n\n' +
                    (sym.doc || '_无文档。_'),
                )
                .join('\n'),
          ),
        ].join('\n\n');
        const rendered = await renderMarkdown(body);
        store.set({
          id,
          data: {
            title: parsed.title,
            file: rel,
            docFormat: parsed.docFormat,
            symbolCount: symbols.length,
            symbols,
          },
          body,
          rendered,
          digest: generateDigest(body),
        });
      }
      }
    },
  };
}
