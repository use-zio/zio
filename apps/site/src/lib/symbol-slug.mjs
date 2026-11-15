// 符号名 → URL 安全 slug。符号名含 `?`、`!`、`*`、`->` 等大量 URL 不安全
// 字符（全表 325 个里有 73 个），路径里不能直接用。规则：保留字母数字与
// `._-`，其余折叠成单个 `-`；清洗后为空的名字（如 `*`、`->`）回退到
// `symbol-<序号>`，序号来自按名称排序后的稳定位置。
// getStaticPaths 与客户端列表必须用同一实现，详情页链接才对得上。
export function symbolSlug(name, fallbackIndex) {
  const slug = name
    .replace(/[^a-zA-Z0-9._-]+/g, '-')
    .replace(/-{2,}/g, '-')
    .replace(/^-+|-+$/g, '');
  if (slug !== '') return slug;
  return `symbol-${fallbackIndex ?? 0}`;
}

// 排序 + slug 一次算完；冲突时追加序号（构造上不会与自然 slug 冲突，
// 自然 slug 至少含一个合法字符，`symbol-N` 含数字）。
export function slugTable(names) {
  const sorted = [...names].sort((a, b) => a.localeCompare(b));
  const table = new Map();
  const used = new Set();
  sorted.forEach((name, index) => {
    let slug = symbolSlug(name, index);
    while (used.has(slug)) slug = `${slug}-${index}`;
    used.add(slug);
    table.set(name, slug);
  });
  return table;
}
