// build-assets.mjs — 站点客户端资产管线（Bun.build，替代 Astro 打包）。
//
// zioge SSR 重写的资产面（ADR-048 §6：构建期 JS 工具链保留——页面由
// apps/server Zio SSR 直出，客户端脚本/样式经这里打包成静态产物，随容器
// 资源区或 --app-web-root 分发）。
//
// 输出 apps/site/dist-zio/：
//   _assets/*.js       入口分包（splitting 共享 CodeMirror 等公共块）
//   _assets/*.css      global/pages/blocks/editor 四张样式表
//   _assets/doc-worker.js   共享会话 Worker（zio-session 运行时拼 URL）
//   wasm/ data/ favicon.svg brand/   public/ 原样拷贝（含 site-content.json）
//   data/site-build-info.json        ADR-049 构建身份（SSR 页脚读取）
//
// 入口清单与原 Astro 页面脚本一一对应：
//   site-entry        全站壳增强（doc-rich/doc-execution/zio-blocks/底部 REPL）
//   repl-entry        首页与在线运行页 REPL 面板
//   zio-blocks-editor 积木工坊
//   function-map      函数地图（列表/图谱）
//   map-view          语言地图（Cytoscape + dagre）
//   agent-entry       Agent 场景页
//   doc-worker        共享会话 Worker

import { cpSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { getBuildInfo } from '../src/lib/build-info.mjs';

const siteRoot = fileURLToPath(new URL('../', import.meta.url));
const dist = join(siteRoot, 'dist-zio');

// _assets 先清后建：Bun.build 不清理 outdir，陈旧 chunk 会累积进部署物。
rmSync(join(dist, '_assets'), { recursive: true, force: true });
mkdirSync(join(dist, '_assets'), { recursive: true });
mkdirSync(join(dist, 'data'), { recursive: true });

const result = await Bun.build({
  entrypoints: [
    join(siteRoot, 'src/entries/site-entry.js'),
    join(siteRoot, 'src/scripts/star-map.ts'),
    join(siteRoot, 'src/entries/repl-entry.js'),
    join(siteRoot, 'src/entries/agent-entry.js'),
    join(siteRoot, 'src/scripts/zio-blocks-editor.ts'),
    join(siteRoot, 'src/scripts/function-map.ts'),
    join(siteRoot, 'src/scripts/map-view.ts'),
    join(siteRoot, 'src/scripts/doc-worker.ts'),
  ],
  outdir: join(dist, '_assets'),
  root: join(siteRoot, 'src'),
  target: 'browser',
  format: 'esm',
  splitting: true,
  minify: true,
  naming: { entry: '[name].[ext]', chunk: 'chunk-[hash].[ext]', asset: '[name]-[hash].[ext]' },
});

if (!result.success) {
  console.error('Bun.build 失败：');
  for (const log of result.logs) console.error(' ', log);
  process.exit(1);
}
for (const artifact of result.outputs) console.log('  js:', artifact.path.slice(dist.length));

// 样式表：源文件原样分发（壳以 <link> 引用；editor.css 由壳与页面共享）。
for (const css of ['global.css', 'pages.css', 'star.css', 'blocks.css', 'editor.css']) {
  cpSync(join(siteRoot, 'src/styles', css), join(dist, '_assets', css));
}

// public/ 原样拷贝（wasm/ data/ favicon.svg brand/）。
cpSync(join(siteRoot, 'public'), dist, { recursive: true });

// ADR-049 构建身份：SSR 壳页脚与 zt-commit 缓存击穿戳共用同一事实源。
const info = getBuildInfo(fileURLToPath(new URL('../../../', import.meta.url)));
writeFileSync(join(dist, 'data', 'site-build-info.json'), JSON.stringify(info, null, 2) + '\n');
console.log(
  `dist-zio: build-info ${info.version} · ${info.commit} · ${info.ref} · ${info.build_time}`,
);
