import { dirname, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const repositoryRoot = fileURLToPath(new URL('../../../../', import.meta.url));

// Keep root Markdown canonical: links into the site's own content pages
// become site routes; every other repository-relative link points at the
// actual repository on GitHub — the docs corpus (docs/design, docs/book,
// docs/blog, docs/plan) is internal and no longer rendered as site routes.
export default {
  name: 'repository-links',
  link(node, ctx) {
    if (!ctx.fileURL || !node.url || /^(?:[a-z][a-z\d+.-]*:|\/|#)/i.test(node.url)) return;
    const [, target, suffix = ''] = node.url.match(/^([^?#]*)(.*)$/);
    const path = relative(repositoryRoot, resolve(dirname(fileURLToPath(ctx.fileURL)), decodeURI(target))).split(sep).join('/');
    if (path.startsWith('../')) return;
    const contentMatch = /^apps\/site\/content\/([^/]+)\.org$/.exec(path);
    if (contentMatch) {
      ctx.setProperty(node, 'url', `/${contentMatch[1]}/${suffix}`);
      return;
    }
    ctx.setProperty(node, 'url', `https://github.com/use-zio/zio/blob/main/${path}${suffix}`);
  },
};
