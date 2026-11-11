// Astro content-layer loader for the org-mode corpus.
//
// Rendering happens here, once, at build time; the generated HTML (plus the
// heading TOC) is stored as entry data and pages render it with set:html.
// A plain recursive walk keeps the loader free of glob dependencies.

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

export function orgLoader({ base }) {
  return {
    name: 'org-loader',
    load({ store, logger }) {
      store.clear();
      const files = walkOrg(base);
      for (const file of files) {
        const rel = relative(base, file).replace(/\.org$/, '').replace(/\/index$/, '');
        if (rel === 'index') continue; // landing page owns /
        const source = readFileSync(file, 'utf8');
        let rendered;
        try {
          rendered = renderOrg(source);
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
      }
      logger.info(`org-loader: ${files.length} files`);
    },
  };
}
