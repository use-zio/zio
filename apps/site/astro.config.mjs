// @ts-check
import { defineConfig } from 'astro/config';
import mdx from '@astrojs/mdx';
import { satteri } from '@astrojs/markdown-satteri';
import repositoryLinks from './src/lib/repository-links.mjs';
import { fileURLToPath } from 'node:url';
import { getBuildInfo } from './src/lib/build-info.mjs';

// Build-time table wrapper: prose <table> renders inside div.table-wrap so
// wide tables scroll horizontally on narrow viewports instead of stretching
// the page (same contract the org pipeline fulfils in org-render.mjs; the
// client-side wrapTables in doc-rich.js stays as a harmless fallback).
// Note: the satteri processor ignores Astro's markdown.rehypePlugins — its
// extension point for hast-level plugins is satteri({ hastPlugins }).
function wrapTables() {
  return {
    name: 'wrap-tables',
    element: {
      filter: ['table'],
      visit(node) {
        return {
          type: 'element',
          tagName: 'div',
          properties: { className: ['table-wrap'] },
          children: [node],
        };
      },
    },
  };
}

// Served from the domain root: / is the landing page; /agent, /intro, /docs,
// /libraries, /reference and /playground are the real routes. `base` stays '/'
// — setting it to '/site' (the old layout) emits every asset and link under
// that prefix, so the routes alone 404.
export default defineConfig({
  site: 'https://zio.lszio.space',
  base: '/',
  integrations: [mdx()],
  markdown: {
    // Dual themes with defaultColor:false: shiki emits --shiki-light /
    // --shiki-dark CSS variables and global.css switches on data-theme —
    // a hardcoded dark build-time theme would stay dark in light mode.
    shikiConfig: {
      langAlias: { zio: 'clojure' },
      themes: { light: 'github-light', dark: 'github-dark' },
      defaultColor: false,
    },
    processor: satteri({ mdastPlugins: [repositoryLinks], hastPlugins: [wrapTables] }),
  },
  vite: {
    define: {
      'import.meta.env.ZIO_BUILD_INFO': JSON.stringify(getBuildInfo(fileURLToPath(new URL('../../', import.meta.url)))),
    },
  },
});
