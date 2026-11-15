// Navigation follows the site's product surface: the content pages
// (intro/syntax/…) plus the reference entries. The repository's docs
// corpus (design/book/blog/plan) is internal and deliberately not routed
// or listed here.
import { getCollection } from 'astro:content';

export async function buildDocTree(base) {
  const pages = await getCollection('pages');
  const titleOf = (entry, fallback) => entry.data?.title ?? entry.body?.match(/^#\s+(.+)$/m)?.[1] ?? fallback;
  const groups = [{
    label: '入门与库',
    items: ['intro', 'syntax', 'libraries'].flatMap((id) => {
      const entry = pages.find((page) => page.id === id);
      return entry ? [{ href: `${base}/${id}/`, title: titleOf(entry, id) }] : [];
    }).concat([
      { href: `${base}/reference/functions/`, title: '函数地图' },
      { href: `${base}/reference/`, title: '库参考 (API)' },
    ]),
  }];
  const nonempty = groups.filter((group) => group.items.length > 0);
  return { groups: nonempty, flat: nonempty.flatMap((group) => group.items) };
}

export function locate(flat, pathname) {
  const clean = pathname.replace(/\/$/, '') + '/';
  const index = flat.findIndex((item) => item.href.replace(/\/$/, '') + '/' === clean);
  return { index, prev: index > 0 ? flat[index - 1] : null, next: index >= 0 && index < flat.length - 1 ? flat[index + 1] : null };
}
