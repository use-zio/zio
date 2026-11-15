// Public capability summaries, not a second task-status ledger. Paca owns scheduling;
// docs/plan/feature-matrix.md owns implementation evidence. Environment tags include targets.
// Links into the docs corpus point at the repository — the corpus is no longer
// rendered as site routes.
export const featureStatuses = {
  covered: '已有合同覆盖',
  experimental: '已有 · 实验性',
  partial: '部分交付',
  planned: '规划中',
} as const;

export const featureEnvironments = {
  browser: '浏览器语言环境',
  native: '原生宿主',
  wasi: 'WASI',
  foreign: '外部语言 / 宿主',
  desktop: '桌面平台',
  edge: '边缘 / MCU',
} as const;

type Feature = {
  id: string;
  title: string;
  status: keyof typeof featureStatuses;
  environments: (keyof typeof featureEnvironments)[];
  description: string;
  limitation: string;
  links: { label: string; path: string }[];
  example?: { code: string; online: boolean; note: string };
};

export const roadmapFeatures: Feature[] = [
  {
    id: 'expressions', title: '表达式、函数与集合', status: 'covered',
    environments: ['browser', 'native'],
    description: '统一的 Lisp 表达式连接局部绑定、函数调用和数据变换。列表、向量、映射与集合是组织程序的起点。',
    limitation: '已有合同覆盖不等于稳定发行；整数除法仍截断，宿主能力也不会由一个表达式自动获得。',
    links: [{ label: '语言语法', path: '/syntax/' }, { label: '语言参考', path: 'https://github.com/use-zio/zio/blob/main/docs/book/language-reference.org' }],
    example: { code: '(let [x 6]\n  (list (+ x 1) (* x x) {:answer 42}))', online: true, note: '纯语言表达式；可在本页 Worker 中运行。' },
  },
  {
    id: 'macros', title: '代码即数据与宏', status: 'experimental',
    environments: ['browser', 'native'],
    description: '引用保留代码结构，宏在求值前变换表达式。已有核心宏，以及实验性的准引用、反引用与拼接。',
    limitation: '不要将现有 defmacro 等同于完整的卫生宏系统；完整 reader 扩展与外语源码块仍有独立规划。',
    links: [{ label: '语法与宏', path: '/syntax/' }, { label: '能力边界', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/feature-matrix.md' }],
    example: { code: "(defmacro unless [test body]\n  (list 'if test nil body))\n(unless false 42)", online: true, note: '定义并显式调用一个宏；打开卡片不会执行代码。' },
  },
  {
    id: 'query', title: '查询语言，而不先执行它', status: 'experimental',
    environments: ['browser', 'native'],
    description: '通过结构化查询认识符号、模块导出与环境能力。describe-symbol、apropos 和 language-capabilities 支持交互式探索。',
    limitation: '查询不会执行被查询函数或文档示例；标准 MCP 本地生命周期已实现；远程 restart 与会话恢复仍未交付，本页 Worker 不等于 MCP 服务。',
    links: [{ label: '查询与交互合同', path: 'https://github.com/use-zio/zio/blob/main/docs/design/ai-language-interaction.org' }, { label: '语言参考', path: 'https://github.com/use-zio/zio/blob/main/docs/book/language-reference.org' }],
    example: { code: "(list\n  (get (describe-symbol 'map) :kind)\n  (get (language-capabilities) :remote-restart))", online: true, note: '读取当前运行环境的真实元数据，不是预置的结果。' },
  },
  {
    id: 'objects', title: 'ZOS 对象与通用函数', status: 'experimental',
    environments: ['browser', 'native'],
    description: '类、实例与槽表达数据身份，通用函数按参数类型选择方法。对象系统属于语言，而非某种 Rust 类型包装。',
    limitation: '目前是 ZOS 子集；完整 MOP、全部方法组合与 condition/restart 不能从现有对象示例推定。',
    links: [{ label: '对象系统参考', path: 'https://github.com/use-zio/zio/blob/main/docs/book/language-reference.org' }, { label: '实现范围', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/feature-matrix.md' }],
    example: { code: '(defclass roadmap-point nil\n  ((x :initarg :x)))\n(def roadmap-p (make-instance roadmap-point :x 10))\n(slot-value roadmap-p :x)', online: true, note: '只使用当前核心的类、实例与槽，不请求宿主能力。' },
  },
  {
    id: 'self-bootstrap', title: '用 Zio 构建 Zio', status: 'experimental',
    environments: ['native'],
    description: '已有 Zio 元循环 reader / evaluator / expander 和首轮自举编译器，Stage 1 / 2 / 3 规范化制品固定点有历史验收。',
    limitation: 'Rust 引导实现与 VM 仍在；自举不等于 Rust-free、优化机器码 AOT 或全发行版自举。',
    links: [{ label: '工具链与自举', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/roadmap.md' }, { label: '自举验收记录', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/feature-matrix.md' }],
    example: { code: 'zio self-build --verify', online: false, note: '原生命令行命令；不能在本页在线运行。' },
  },
  {
    id: 'artifacts', title: '从源码到镜像与应用产物', status: 'partial',
    environments: ['native', 'browser', 'wasi'],
    description: '已有便携字节码、运行时镜像和 native / browser / WASI 应用导出路径。开发发行与最小应用分开交付。',
    limitation: 'native 应用目前是运行时加负载，不是机器码 AOT；browser 导出仍有真实浏览器应用验收缺口，WASI 也有独立环境验收要求。本页运行表达式不替代导出验收。',
    links: [{ label: '产物与验收矩阵', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/feature-matrix.md' }, { label: '当前发行范围', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/release.md' }],
  },
  {
    id: 'reliability', title: '一致的执行与长会话可靠性', status: 'partial',
    environments: ['native', 'browser'],
    description: '复用 AST、字节码和 Zio 元循环执行合同，继续补齐行为一致性、资源约束、恢复与长会话生命周期。原生 harness 已有输出、fuel、超时与检查点取消。',
    limitation: '不可返回检查点的原生调用仍需进程隔离；AST condition/restart 已部分实现，VM / 元循环执行路径仍待支持，内存预算与长会话回收尚未完成。页面的 Worker 终止不等于原生 harness 合同。',
    links: [{ label: '执行与可靠性边界', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/feature-matrix.md' }, { label: '语言交互方向', path: 'https://github.com/use-zio/zio/blob/main/docs/design/ai-language-interaction.org' }],
  },
  {
    id: 'distribution', title: '更少的公共包，完整的开发发行', status: 'partial',
    environments: ['native', 'browser'],
    description: '已有 0.2.2 alpha 和安装资源；目标收敛公共入口，同时保留内部 crates 的合理边界，让解释器、编译器、编辑器资源与文档一起可用。',
    limitation: '目标 npm 名称 @zio-lang/zio-cli、@zio-lang/zio-core 尚未发布；Rust 公共包名称未定。当前仍是 @lszio 包与独立浏览器 WASM；统一 zio mcp 也是目标，不是现有命令。',
    links: [{ label: '当前可安装版本', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/release.md' }, { label: '发行演进', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/roadmap.md' }],
  },
  {
    id: 'embedding', title: '直接嵌入 Rust 与 JavaScript 应用', status: 'planned',
    environments: ['native', 'browser', 'foreign'],
    description: '在已有 Rust core 与浏览器 WASM 入口上，建立清晰的公共嵌入接口、值转换、会话与权限生命周期，而不要求应用启动完整开发工具。',
    limitation: '统一、稳定的公共嵌入合同尚待交付；目标 zio_core.wasm 不是当前 wasm-bindgen 产物 zio_core_bg.wasm 的已完成更名。',
    links: [{ label: '嵌入与发行方向', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/roadmap.md' }, { label: '当前接口边界', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/feature-matrix.md' }],
  },
  {
    id: 'foreign-engines', title: '外语引擎是库，不限于 QuickJS', status: 'partial',
    environments: ['native', 'browser', 'foreign'],
    description: '原生 QuickJS profile 已实验性交付，浏览器有独立 JS 互操作入口。方向是一个通用引擎协议，覆盖多运行时 profile，而非把 JavaScript 定义成 QuickJS。',
    limitation: '通用协议、Node / TypeScript、Rust / Python / Go 适配器与 inline / tagged source 尚未实现；现有浏览器 JS 入口不代表这些目标已支持。DOM 示例请使用独立 Playground。',
    links: [{ label: '外语引擎合同', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/history/specs/2026-10-19-zio-foreign-engine-adapter.md' }, { label: 'DOM Playground', path: '/playground/' }],
  },
  {
    id: 'foreign-exports', title: '让宿主语言调用 Zio 模块', status: 'planned',
    environments: ['foreign'],
    description: '将 JS / Python 可导入的宿主模块输出，与执行外语代码的引擎适配区分开；转译也必须单独定义语义与支持范围。',
    limitation: '现有应用导出、WASM 入口与运行时镜像不等于 JavaScript / Python 宿主模块，也不等于完整源码转译。当前没有可演示的新后端。',
    links: [{ label: '宿主模块与产物路线', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/roadmap.md' }, { label: '能力真值表', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/feature-matrix.md' }],
  },
  {
    id: 'platforms', title: 'Linux 起步，走向 Windows / macOS / ARM', status: 'partial',
    environments: ['native', 'desktop'],
    description: '当前 alpha 原生发行覆盖 Linux x86_64 / aarch64。下一步按平台分别建立安装、工具与应用产物验收，继续扩展 ARM 场景。',
    limitation: 'Windows、macOS 与更多 ARM 目标是规划，不是当前发布支持声明；Linux aarch64 也不代表所有 ARM 设备均可运行。',
    links: [{ label: '已发布平台', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/release.md' }, { label: '跨平台方向', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/roadmap.md' }],
  },
  {
    id: 'edge-mcu', title: '边缘设备与 ESP32 固件', status: 'planned',
    environments: ['edge'],
    description: '从边缘宿主到 MCU 分开建模：边缘可消费适配后的运行时，ESP32 则需要明确芯片 / SDK、内存与固件制品合同。',
    limitation: '目前没有 ESP32、MCU 固件后端、设备驱动或刷写流程。WASM / WASI 应用产物不等于 MCU 固件；在线页面也不能访问设备。',
    links: [{ label: '边缘与 MCU 方向', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/roadmap.md' }, { label: '当前能力范围', path: 'https://github.com/use-zio/zio/blob/main/docs/plan/feature-matrix.md' }],
  },
];

export const roadmapStages = [
  {
    id: 'language', title: '语言与首轮自举', state: '已有实验基础', status: 'experimental',
    description: '先让表达式、函数、数据、宏与 ZOS 形成独立语言，再让 Zio 表达自己的 reader、求值器与编译器。',
    dependency: '共同起点：语言语义与源码位置合同。',
    outcome: '已有 AST、字节码、Zio 元循环和首轮自举；Rust 引导与 VM 保留。',
    features: ['expressions', 'macros', 'query', 'objects', 'self-bootstrap'],
  },
  {
    id: 'consistency', title: '一致性与可靠性', state: '部分交付 · 优先补齐', status: 'partial',
    description: '让不同执行路径遵循同一合同，错误、能力边界与长会话行为可解释、可恢复、可验收。',
    dependency: '依赖 01：语言语义与执行基线；为后续嵌入提供生命周期保证。',
    outcome: '继续完成执行对照、资源限制、condition/restart 与会话回收。',
    features: ['reliability', 'query'],
  },
  {
    id: 'delivery', title: '完整发行与直接嵌入', state: '已有产物 · 统一入口规划中', status: 'partial',
    description: '区分开发工具、字节码、镜像与最小应用；减少面向使用者的公共包，同时让 Rust / JS 应用直接嵌入语言。',
    dependency: '依赖 01 + 02：稳定的制品、能力与会话合同；不是合并所有内部 crates。',
    outcome: '既有导出路径继续验收；新包名、统一 CLI 与公共嵌入接口尚待交付。',
    features: ['artifacts', 'distribution', 'embedding'],
  },
  {
    id: 'platforms', title: '跨平台与外语输出', state: '局部基础 · 扩展规划中', status: 'partial',
    description: '在已发布 Linux 平台上扩展桌面与 ARM 验收；外语引擎、宿主模块输出和转译分别定义边界。',
    dependency: '依赖 02 + 03：一致的语义、嵌入接口与可重复的发行验收。',
    outcome: 'QuickJS / 浏览器 JS 是现有入口；Windows、macOS、新外语适配与模块输出仍是目标。',
    features: ['foreign-engines', 'foreign-exports', 'platforms'],
  },
  {
    id: 'edge', title: '边缘运行与 MCU 固件', state: '规划中', status: 'planned',
    description: '把宿主边缘部署与 ESP32 MCU 固件当成不同目标，按设备资源与权限选择可裁剪的交付形态。',
    dependency: '依赖 03 + 04：明确目标平台、资源预算、宿主接口与制品；MCU 另需固件后端。',
    outcome: '先定义芯片 / SDK、资源与固件验收，不把现有 WASM 支持等同于 ESP32 支持。',
    features: ['edge-mcu'],
  },
] as const;
