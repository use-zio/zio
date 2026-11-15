import { dirname, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const repositoryRoot = fileURLToPath(new URL('../../../../', import.meta.url));

// Keep root Markdown canonical: relative document links become site routes,
// while source-file links point to the actual repository, never a fake page.
export default {
  name: 'repository-links',
  link(node, ctx) {
    if (!ctx.fileURL || !node.url || /^(?:[a-z][a-z\d+.-]*:|\/|#)/i.test(node.url)) return;
    const [, target, suffix = ''] = node.url.match(/^([^?#]*)(.*)$/);
    const path = relative(repositoryRoot, resolve(dirname(fileURLToPath(ctx.fileURL)), decodeURI(target))).split(sep).join('/');
    if (path.startsWith('../')) return;
    const mdMatch = /^(docs|book|blog|plan)\/(.+)\.md$/.exec(path);
    if (mdMatch) {
      ctx.setProperty(node, 'url', `/${mdMatch[1]}/${mdMatch[2]}/${suffix}`);
      return;
    }
    // Unified docs layout (design→/docs, manual→/book, blog→/blog);
    // index.org is the hub intro and maps to the section root.
    const orgMatch = /^docs\/(design|manual|blog)\/(.+)\.org$/.exec(path);
    if (orgMatch) {
      const section = { design: 'docs', manual: 'book', blog: 'blog' }[orgMatch[1]];
      const base = orgMatch[2] === 'index' ? `${section}` : `${section}/${orgMatch[2]}`;
      ctx.setProperty(node, 'url', `/${base}/${suffix}`);
      return;
    }
    ctx.setProperty(node, 'url', `https://github.com/use-zio/zio/blob/main/${path}${suffix}`);
  },
};
