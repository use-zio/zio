import { defineCollection } from 'astro:content';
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
// The repository's docs/ corpus (design/book/blog/plan) is internal and
// deliberately NOT a collection: the site renders the curated product
// surface only.
const pages = defineCollection({
  loader: orgLoader({
    base: fileURLToPath(new URL('../content/', import.meta.url)),
    skipIndex: true,
  }),
  schema: orgSchema,
});

// Library reference extracted from the repo's Zio sources (libs/). One
// entry per file; the source comment is the only place documentation
// lives (ADR-047: plain `;;` blocks + `#+DOC_FORMAT:` header, exposed as
// the entry's docFormat).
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
    docFormat: z.string(),
    symbolCount: z.number(),
    symbols: z.array(z.object({ name: z.string(), kind: z.string() })),
  }),
});

// The repo's own tooling, written in zio itself (tools/zio/). Same
// extraction as the library reference — the scripts ARE documentation and
// runnable examples of scripting zio with zio.
const tools = defineCollection({
  loader: zioLibDocs([
    { dir: fileURLToPath(new URL('../../../tools/zio/', import.meta.url)), prefix: '' },
  ]),
  schema: z.object({
    title: z.string(),
    file: z.string(),
    docFormat: z.string(),
    symbolCount: z.number(),
    symbols: z.array(z.object({ name: z.string(), kind: z.string() })),
  }),
});

export const collections = { pages, api, tools };
