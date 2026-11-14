import { defineCollection } from 'astro:content';
import { glob } from 'astro/loaders';
import { z } from 'astro/zod';
import { fileURLToPath } from 'node:url';
import { zioLibDocs } from './lib/zio-lib-docs.mjs';
import { orgLoader } from './lib/org-loader.mjs';

// Org corpus schema: the loader renders org → HTML at build time and stores
// the result (plus heading TOC) as entry data; pages mount it with set:html.
const orgSchema = z.object({
  title: z.string(),
  description: z.string(),
  order: z.number().default(0),
  html: z.string(),
  headings: z.array(z.object({ depth: z.number(), text: z.string(), id: z.string() })),
});

// Subpages live as plain .org files outside src/ (content/), so product
// docs stay editable without touching a component. Rendering (uniorg →
// HTML + zio block markers + heading TOC) happens once in the loader.
const pages = defineCollection({
  loader: orgLoader({
    base: fileURLToPath(new URL('../content/', import.meta.url)),
    skipIndex: true,
  }),
  schema: orgSchema,
});

// Docs, manual and blog share one org corpus under the repo's docs/ tree:
//   docs/design  → /docs/…   (语言设计)
//   docs/manual  → /book/…   (语法手册)
//   docs/blog    → /blog/…   (设计阐述)
// One loader per section; `prefix` scopes the walk and is stripped from ids,
// so the URL space stays /docs/ /book/ /blog/ with slug = file name.
// Each section's index.org stays in the collection as the hub page's lead.
const docsBase = fileURLToPath(new URL('../../../docs/', import.meta.url));
const docs = defineCollection({
  loader: orgLoader({ base: docsBase, prefix: 'design', name: 'org-loader:docs' }),
  schema: orgSchema,
});
const book = defineCollection({
  loader: orgLoader({ base: docsBase, prefix: 'manual', name: 'org-loader:book' }),
  schema: orgSchema,
});
const blog = defineCollection({
  loader: orgLoader({ base: docsBase, prefix: 'blog', name: 'org-loader:blog' }),
  schema: orgSchema,
});

// plan/ remains Markdown, loaded in place; repository-links.mjs turns its
// relative links into site routes at render time.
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
