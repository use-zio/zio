// Navigation follows the repository's documentation responsibilities.
// docs/book/blog are org collections (ordered by #+ORDER frontmatter,
// titles from #+TITLE); plan/ remains Markdown, ordered by file name.
import { getCollection } from 'astro:content';

const ORG_SECTIONS = new Set(['docs', 'book', 'blog']);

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
  for (const [section, label] of [['docs', '语言设计'], ['book', '语法手册'], ['blog', '设计阐述'], ['plan', '实施计划']]) {
    const entries = (await getCollection(section))
      .filter((entry) => !entry.id.startsWith('history/') && !(ORG_SECTIONS.has(section) && entry.id === 'index'))
      .sort((a, b) => (ORG_SECTIONS.has(section)
        ? (a.data.order - b.data.order) || a.id.localeCompare(b.id)
        : a.id.localeCompare(b.id)));
    groups.push({ label, items: entries.map((entry) => ({
      href: `${base}/${section}/${entry.id}/`,
      title: ORG_SECTIONS.has(section) ? entry.data.title : titleOf(entry, entry.id),
    })) });
  }
  const nonempty = groups.filter((group) => group.items.length > 0);
  return { groups: nonempty, flat: nonempty.flatMap((group) => group.items) };
}

export function locate(flat, pathname) {
  const clean = pathname.replace(/\/$/, '') + '/';
  const index = flat.findIndex((item) => item.href.replace(/\/$/, '') + '/' === clean);
  return { index, prev: index > 0 ? flat[index - 1] : null, next: index >= 0 && index < flat.length - 1 ? flat[index + 1] : null };
}
