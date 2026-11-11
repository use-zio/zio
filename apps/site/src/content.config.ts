import { defineCollection } from 'astro:content';
import { glob } from 'astro/loaders';
import { z } from 'astro/zod';
import { fileURLToPath } from 'node:url';
import { zioLibDocs } from './lib/zio-lib-docs.mjs';
import { orgLoader } from './lib/org-loader.mjs';

// Subpages live as plain .org files outside src/ (content/), so product
// docs stay editable without touching a component. Rendering (uniorg →
// HTML + zio block markers + heading TOC) happens once in the loader.
const pages = defineCollection({
  loader: orgLoader({
    base: fileURLToPath(new URL('../content/', import.meta.url)),
  }),
  schema: z.object({
    title: z.string(),
    description: z.string(),
    order: z.number().default(0),
    html: z.string(),
    headings: z.array(z.object({ depth: z.number(), text: z.string(), id: z.string() })),
  }),
});

// Resolve against this file, not the shell's cwd: apps/site is two levels
// below the repository whose Markdown remains the single source of truth.
const docs = defineCollection({
  loader: glob({ pattern: '**/*.md', base: fileURLToPath(new URL('../../../docs/', import.meta.url)), generateId: ({ entry }) => entry.replace(/\.md$/, '') }),
});
const book = defineCollection({
  loader: glob({ pattern: '**/*.md', base: fileURLToPath(new URL('../../../book/', import.meta.url)), generateId: ({ entry }) => entry.replace(/\.md$/, '') }),
});
const blog = defineCollection({
  loader: glob({ pattern: '**/*.md', base: fileURLToPath(new URL('../../../blog/', import.meta.url)), generateId: ({ entry }) => entry.replace(/\.md$/, '') }),
});
const plan = defineCollection({
  loader: glob({ pattern: '**/*.md', base: fileURLToPath(new URL('../../../plan/', import.meta.url)), generateId: ({ entry }) => entry.replace(/\.md$/, '') }),
});

// Library reference extracted from `;; doc:` comment blocks in the repo's
// Zio sources (libs/). One entry per file; the source comment is the only
// place documentation lives.
const api = defineCollection({
  loader: zioLibDocs([
    { dir: fileURLToPath(new URL('../../../libs/', import.meta.url)), prefix: '' },
    // The stdlib source is embedded in zio-core; keep its reference pages.
    {
      dir: fileURLToPath(new URL('../../../langs/core/assets/std/', import.meta.url)),
      prefix: 'std/',
    },
  ]),
  schema: z.object({
    title: z.string(),
    file: z.string(),
    symbolCount: z.number(),
    symbols: z.array(z.object({ name: z.string(), kind: z.string() })),
  }),
});

export const collections = { pages, docs, book, blog, plan, api };
