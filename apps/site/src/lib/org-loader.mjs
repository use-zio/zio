// Astro content-layer loader for the org-mode corpus.
//
// Rendering happens here, once, at build time; the generated HTML (plus the
// heading TOC) is stored as entry data and pages render it with set:html.
// A plain recursive walk keeps the loader free of glob dependencies.
//
// One loader, several corpora:
// - `base`   root directory to walk for .org files
// - `prefix` load only base/<prefix>/ and strip that prefix from entry ids
//   (docs/, manual/, blog/ all live under the repo's docs/ tree but map to
//   different URL sections)
// - `skipIndex` drop <root>/index.org — the landing page owns that route;
//   section hubs instead consume index entries themselves.

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';
import { renderOrg } from './org-render.mjs';

function walkOrg(dir, out = []) {
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    if (statSync(full).isDirectory()) walkOrg(full, out);
    else if (name.endsWith('.org')) out.push(full);
  }
  return out;
}

export function orgLoader({ base, prefix = '', name, skipIndex = false }) {
  const loaderName = name ?? (prefix ? `org-loader:${prefix}` : 'org-loader');
  return {
    name: loaderName,
    load({ store, logger }) {
      store.clear();
      const root = prefix ? join(base, prefix) : base;
      const files = walkOrg(root);
      let count = 0;
      for (const file of files) {
        const rel = relative(root, file).replace(/\.org$/, '').replace(/\/index$/, '');
        if (skipIndex && rel === 'index') continue; // landing page owns /
        const source = readFileSync(file, 'utf8');
        let rendered;
        try {
          rendered = renderOrg(source, { filePath: file });
        } catch (error) {
          logger.error(`org render failed for ${file}: ${error}`);
          continue;
        }
        store.set({
          id: rel,
          data: {
            title: rendered.title,
            description: rendered.description,
            order: rendered.order,
            html: rendered.html,
            headings: rendered.headings,
          },
        });
        count++;
      }
      logger.info(`${loaderName}: ${count} entries from ${files.length} files`);
    },
  };
}
