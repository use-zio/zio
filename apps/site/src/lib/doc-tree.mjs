// 文档导航树(P4 IA):四个分组覆盖全部文档路由,顺序即上下篇顺序。
// URL 全部保持现状——intro 等仍在原路径,只是导航归属文档体系。
import { getCollection } from 'astro:content';

export async function buildDocTree(base) {
  const pages = await getCollection('pages');
  const docs = (await getCollection('docs')).sort((a, b) => a.id.localeCompare(b.id));
  const book = (await getCollection('book')).sort((a, b) => a.id.localeCompare(b.id));

  const titleOf = (e, fallback) => e.data?.title ?? e.body?.match(/^#\s+(.+)$/m)?.[1] ?? fallback;

  const byId = (id) => pages.find((e) => e.id === id);
  const intro = byId('intro');
  const syntax = byId('syntax');
  const libraries = byId('libraries');

  const groups = [
    {
      label: '入门',
      items: [
        intro && { href: `${base}/intro/`, title: titleOf(intro, '认识 Zio') },
        syntax && { href: `${base}/syntax/`, title: titleOf(syntax, '语法入门') },
      ].filter(Boolean),
    },
    {
      label: '指南',
      items: docs.map((e) => ({ href: `${base}/docs/${e.id}/`, title: titleOf(e, e.id) })),
    },
    {
      label: '教程与手册',
      items: book.map((e) => ({ href: `${base}/book/${e.id}/`, title: titleOf(e, e.id) })),
    },
    {
      label: '库与参考',
      items: [
        libraries && { href: `${base}/libraries/`, title: titleOf(libraries, '库介绍') },
        { href: `${base}/reference/`, title: '库参考(API)' },
      ].filter(Boolean),
    },
  ].filter((g) => g.items.length > 0);

  const flat = groups.flatMap((g) => g.items);
  return { groups, flat };
}

// 给定当前 pathname,返回 { group, index }:用于侧栏高亮与上下篇。
export function locate(flat, pathname) {
  const clean = pathname.replace(/\/$/, '') + '/';
  const index = flat.findIndex((it) => it.href.replace(/\/$/, '') + '/' === clean);
  return { index, prev: index > 0 ? flat[index - 1] : null, next: index >= 0 && index < flat.length - 1 ? flat[index + 1] : null };
}
