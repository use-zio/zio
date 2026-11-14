// md→org corpus migration tool (delegates to apps/site/scripts/md2org.mjs,
// whose remark deps live in apps/site/node_modules).
//
//   bun tools/md2org.mjs [--write]
//
// The real converter imports remark-parse / remark-gfm / org-render.mjs from
// apps/site, so the implementation lives there where module resolution can
// find them; this shim only forwards, it has no bare imports of its own.
await import(new URL('../apps/site/scripts/md2org.mjs', import.meta.url));
