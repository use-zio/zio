// 首页信息流（按 zio-ia 任务序）：价值主张+真机演示 → 快速开始三步
// → 按任务选库（列表，非卡片墙） → 语言特性（精简核心能力并直链特性地图与文档）→ 性能基准与路线入口。
// 单一数据源：zioge SSR 构建器（build-site-graph.mjs）消费；站内链接在构建期
// 逐条对照已知路由面校验（悬空即构建失败）。
export const scenes = [
  { task: '脚本自动化', body: '组合函数、读写数据，用命令行参数连接日常任务。', href: '/reference/rill-cli/', label: 'Rill 命令行库' },
  { task: '数据处理', body: '集合操作、流水线与数据规则，整理结构化信息。', href: '/reference/', label: '库与 API' },
  { task: '浏览器交互', body: '通过 JavaScript 互操作访问页面对象，即刻可试。', href: '/playground/', label: '在线运行' },
  { task: '数值计算', body: '精确数值塔与向量张量计算；原生能力边界见文档。', href: '/reference/numa-vector/', label: 'Numa 数值库' },
  { task: '查函数写代码', body: '函数地图搜索全部符号，看示例、直接在页面里运行。', href: '/reference/functions/', label: '函数地图' },
  { task: 'Agent 编排', body: '组织模型调用、工具和会话；loom 是独立仓库，见其文档。', href: 'https://github.com/use-zio/loom', label: 'Loom 会话库' },
];
export const features = [
  { name: '精简核心与精确数值', href: '/roadmap/#feature-core-lisp', body: '18 核心特殊形式、Lisp-2、BigInt/分数/复数与不可变持久集合（已实测）。' },
  { name: '同像性与宏系统', href: '/roadmap/#feature-macros-hygiene', body: '代码即数据、准引用与展开期变换，支撑前端自举与词法扩展（实验基线）。' },
  { name: '代数效应与完整续体', href: '/roadmap/#feature-effects-v2', body: '一等 handler、call-cc 与四级零捕获 VM，统一异常、依赖注入与异步（ADR-088 · M1）。' },
  { name: 'ZOS 对象、AMOP 与局部装配', href: '/roadmap/#feature-zos-amop', body: '多分派泛型函数、事务热更新、元对象协议与词法/动态双轨装配（ADR-089 · M1）。' },
  { name: '原生渐进类型与分层调度', href: '/roadmap/#feature-type-system', body: '零语法破坏的 declare 类型检查（ADR-093）与 Fiber→分布式四级调度（ADR-092）。' },
  { name: '能力边界与实测执行基准', href: '/benchmarks/', body: '启动器最小授权、预算取消，以及冷进程/热 VM 透明实测数据。' },
];
// 站内相对路径不带 base（渲染方决定前缀）；仓库链接（docs 语料等）是绝对 URL。
export const steps = [
  { n: 1, title: '认识 Zio', body: '五分钟建立直觉；页面上的每段代码都能改了就跑。', href: '/intro/', cta: '开始阅读 →' },
  { n: 2, title: '特性地图与进度', body: '一页看清全部核心特性、ADR 架构定案与当前真实实现进度。', href: '/roadmap/', cta: '查看特性地图 →' },
  { n: 3, title: '执行性能基准', body: '查看 Release 实测数据：跨语言冷进程对照、热 VM 与续体捕获开销。', href: '/benchmarks/', cta: '查看 Benchmark →' },
];
