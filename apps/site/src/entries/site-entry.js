// 全站共享客户端增强（全站壳脚本，SSR 壳 apps/server/html.zio 每页引入）：
// 彩虹括号/表格包裹/mermaid、文档执行面板、org 代码块编辑运行、底部常驻 REPL、
// 顶栏全站搜索的即时结果（无 JS 时搜索框是原生表单）。
import '../scripts/doc-rich.js';
import '../scripts/doc-execution';
import { initZioBlocks } from '../scripts/zio-blocks';
import '../scripts/zio-repl-bottom';
import '../scripts/site-search';

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', () => initZioBlocks(), { once: true });
} else {
  initZioBlocks();
}
