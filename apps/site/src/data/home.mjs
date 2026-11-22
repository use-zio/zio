// 首页信息流（P4 迭代，按 zio-ia 任务序）：价值主张+真机演示 → 快速开始三步
// → 按任务选库（列表，非卡片墙） → 语言特性（每条跳到对应文档）→ 版本动态。
// 每个区块回答“下一步去哪”，不再堆无跳转的卡片。
// 单一数据源：Astro 首页与 zioge SSR 构建器（build-site-graph.mjs）同源消费。
export const scenes = [
  { task: '脚本自动化', body: '组合函数、读写数据，用命令行参数连接日常任务。', href: '/libraries/rill/', label: 'Rill 命令行库' },
  { task: '数据处理', body: '集合操作、流水线与数据规则，整理结构化信息。', href: '/libraries/std/', label: '标准库' },
  { task: '浏览器交互', body: '通过 JavaScript 互操作访问页面对象，即刻可试。', href: '/playground/', label: '在线运行' },
  { task: '数值计算', body: '向量与张量计算；原生操作的能力边界见文档。', href: '/libraries/numa/', label: 'Numa 数值库' },
  { task: '查函数写代码', body: '函数地图搜索全部符号，看示例、直接在页面里运行。', href: '/reference/functions/', label: '函数地图' },
  { task: 'Agent 编排', body: '组织模型调用、工具和会话；loom 是独立仓库，见其文档。', href: 'https://github.com/use-zio/loom', label: 'Loom 会话库' },
];
export const features = [
  { name: '表达式组成程序', href: '/syntax/', body: '统一的 S 表达式描述计算：调用、条件与绑定自然组合。' },
  { name: '函数与数据', href: '/tutorial/', body: '函数可传递可返回；列表、向量、映射与集合组织数据流。' },
  { name: '代码即数据', href: '/syntax/', body: '引用与准引用保留结构，宏在求值前变换表达式。' },
  { name: '对象与多分派', href: 'https://github.com/use-zio/zio/blob/main/docs/design/zos-spec.org', body: '类描述对象，通用函数按参数类型选择方法。' },
  { name: '完整续体与条件系统', href: 'https://github.com/use-zio/zio/blob/main/docs/book/language-reference.org', body: 'call/cc、dynamic-wind、restart 与清理语义，SICP 级控制流。' },
  { name: 'Common Lisp 形状', href: '/cl-compat/', body: 'defun、defvar、labels 等 CL 形状在 zio 里直接可用。' },
];
// 站内相对路径不带 base（渲染方决定前缀）；仓库链接（docs 语料等）是绝对 URL。
export const steps = [
  { n: 1, title: '认识 Zio', body: '五分钟建立直觉；页面上的每段代码都能改了就跑。', href: '/intro/', cta: '开始阅读 →' },
  { n: 2, title: '跟着教程写', body: '从值与函数到宏与续体的渐进路线，示例共享一个会话。', href: '/tutorial/', cta: '进入教程 →' },
  { n: 3, title: '查语法与函数', body: '语法参考覆盖全部形状；函数地图可搜索、可运行、可测。', href: '/reference/functions/', cta: '函数地图 →' },
];
