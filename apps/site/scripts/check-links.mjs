// Static link check for the built site.
//
// Walks the dist directory, extracts every href/src starting with one of the
// corpus route prefixes (/docs, /book, /blog) from generated .html files, and
// asserts that the target exists as a directory index (…/index.html) or a
// plain file in the output. An external BASE distinguishes raw corpus copies
// (docs/**.org under the html root) from Astro pages.
//
//   cd apps/site && bun scripts/check-links.mjs <distDir> [<reportFile>]
//
// Exit code 1 when any target is missing; the full report is written to the
// report file (default /tmp/zio-w2-link-report.txt).

import { readFileSync, writeFileSync, readdirSync, statSync, existsSync } from 'node:fs';
import { join, relative } from 'node:path';

const dist = process.argv[2];
if (!dist || !existsSync(dist)) {
  console.error('usage: bun scripts/check-links.mjs <distDir> [reportFile]');
  process.exit(2);
}
const reportPath = process.argv[3] ?? '/tmp/zio-w2-link-report.txt';
const PREFIXES = ['/docs', '/book', '/blog'];

function walk(dir, out = []) {
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    if (statSync(full).isDirectory()) walk(full, out);
    else if (name.endsWith('.html')) out.push(full);
  }
  return out;
}

function stripTags(html) {
  return html;
}

const files = walk(dist);
const seen = new Map(); // href -> first page that references it
for (const file of files) {
  const html = readFileSync(file, 'utf8');
  for (const m of html.matchAll(/(?:href|src)="([^"]+)"/g)) {
    const url = m[1];
    if (!PREFIXES.some((p) => url === p || url.startsWith(p + '/') || url.startsWith(p + '?') || url.startsWith(p + '#'))) continue;
    const [pathPart, frag = ''] = url.split(/(?=[?#])/);
    if (!seen.has(pathPart)) seen.set(pathPart, []);
    seen.get(pathPart).push({ page: relative(dist, file), frag });
  }
}

function targetExists(pathPart) {
  const clean = pathPart.split('?')[0];
  if (existsSync(join(dist, clean.replace(/\/$/, '') + '.html'))) return true;
  if (existsSync(join(dist, clean, 'index.html'))) return true;
  if (existsSync(join(dist, clean))) return true; // raw corpus files (docs/**.org)
  return false;
}

const lines = [];
let bad = 0;
for (const [href, refs] of [...seen.entries()].sort()) {
  const ok = targetExists(href);
  if (!ok) bad++;
  lines.push(`${ok ? 'OK  ' : 'MISS'} ${href}  (${refs.length} ref${refs.length > 1 ? 's' : ''}, e.g. ${refs[0].page}${refs[0].frag})`);
}
lines.push('');
lines.push(`pages scanned: ${files.length}`);
lines.push(`unique /docs|/book|/blog targets: ${seen.size}`);
lines.push(`missing: ${bad}`);
writeFileSync(reportPath, lines.join('\n') + '\n');
console.log(lines.slice(-4).join('\n'));
console.log(`report: ${reportPath}`);
if (bad > 0) {
  console.log(lines.filter((l) => l.startsWith('MISS')).join('\n'));
  process.exit(1);
}
