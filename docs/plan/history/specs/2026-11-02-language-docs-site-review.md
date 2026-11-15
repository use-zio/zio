# Zio 四栏目站点与交互文档设计评审

日期：2026-11-02。状态：**Proposal / 信息架构与实施计划，未修改网站代码**。

本轮只交付文档，后续由其他 agent 按工作包实施。不新增前端框架、账号、云端执行、自动评分或学习进度系统。复用 Astro/MDX、Pagefind、现有主题 token／明暗主题、Repl 与 WASM Worker。

关联：[双项目架构与九模块评审](../language-ecosystem-review.md)、[IO 适配评审](2026-11-02-composable-io-review.md)、[分阶段路线与多 agent 分工](../ecosystem-roadmap.md)。现行语义以[语言参考](../../../book/language-reference.md)和[能力矩阵](../../feature-matrix.md)为准。

## 1. 现状与问题

- `apps/site/src/layouts/Base.astro` 现导航为 Docs／Playground／Libraries／Roadmap；现首页已经有 hero、REPL 与任务入口，不必重写应用壳。
- `src/content.config.ts` 对 `docs/**/*.md`、book、blog 递归加载，现有评审已能生成文档页。缺口是组织／发现性，不是缺一个导入系统。
- `content/**/*.mdx` 已由 pages collection 自动出页，可用 `content/design/index.mdx` 与 `content/ecosystem/index.mdx` 添加未来入口，不新增 collection。
- `DocExecution.astro`／`doc-execution.ts`／`doc-worker.ts` 已提供页内编辑执行、加载／停止／重置与超时；增强标记与宿主说明仍需按内容逐项组织。
- 当前源码可见不等于本轮浏览器交互验收。下文目标与验收不是已经交付的网站行为；本轮只构建和检查评审文档发布。

## 2. 四个栏目：固定归属与 URL

| 顶层栏目 | URL | 核心问题 | 内容归属与现有入口 |
| --- | --- | --- | --- |
| 主页 | `/` | Zio 是什么，如何开始 | 通用 Lisp 定位、开始学习、在线运行、首课、真实能力与限制 |
| 文档 | `/docs/` | 我怎样完成一件事 | 零基础、教程、任务指南、语言／API 参考；保留 book／docs／API 原 URL |
| 设计 | `/design/` | 为什么这样设计，有何代价 | 原则、九模块地图、学习路径、具名语言机制比较、已采纳／提案标签 |
| 生态 | `/ecosystem/` | 有哪些库／工具，在哪运行 | 库、工具、嵌入与互操作、独立应用、支持矩阵与路线 |

顶层只保留这四项。Logo 与“主页”都回根路径；Playground 作为右侧“在线运行”工具按钮，库目录／API／路线保留原 URL 并从相应栏目进入，不加第五个顶层标签。所有 URL 继续遵守现有 BASE_URL 处理，不能硬编码只适合域名根路径的链接。

Canonical reference／review 仍在 `/docs/...`。Design／Ecosystem 是组织入口与导读，不全文复制或移动这些文档。现有搜索仍用 Pagefind，不建立平行全文索引或第二份语义参考。

## 3. 版式与首页内容顺序

沿用轻量技术文档风格，优先用现有排版、间距与 token；不在此次内容评审中批准大规模视觉组件重写。

### 3.1 主页

桌面首屏两列：左侧一句通用 Lisp 定位、“开始学习／在线运行”两个行动；右侧复用 `Repl.astro`。窄屏单列，定位和主要行动先出现，编辑器保持可操作宽度。首个程序固定为：

```lisp
(println (+ 1 2 3))
```

预期 stdout 为 `6`；返回值另列，避免把 print 的返回值误认为 stdout。该表达式本轮已在现有 native CLI 二进制运行，浏览器 profile 的验收留到 W02。

首屏以下依次：

1. **十分钟第一课**：表达式→编辑加数→输出→一次可恢复的错误→下一步函数。用任务入口替代泛泛“高性能／AI-native”卖点。
2. **三个可验证概念**：代码即数据、宏、对象／协议。作者必须从现行参考或合同中选例并在对应 profile 实跑；不把目标 API 填进可执行卡片。
3. **从任务到库**：文本／CLI→std／Rill，数组→Numa，模型／工具会话→Loom，学习研究→learning；每项带状态和目标平台。
4. **真实版本与宿主限制**：支持矩阵、发行来源、browser／native 差异、长期会话已知风险。Planned 能力不放进无状态标记的现成功能卡。

### 3.2 文档

桌面三栏：左侧学习／查询导航，中间正文，右侧本页目录；窄屏折叠两侧导航，正文与执行面板不横向溢出。表格可在自身容器滚动，不拉宽整页。示例编辑器使用独立可滚动区域，按钮与状态可键盘操作。

入口分为“零基础入门／教程／任务指南／语言与 API 参考”；保留 book、reference、docs 深链，不改旧 URL 来换导航外观。教程有目标和可完成的练习，reference 讲完整行为与边界，二者互链而非复制。

### 3.3 设计

先列设计原则与九模块地图，再展示学习路径：REPL、类型、数值塔、FFI、ZOS、错误处理、IO、异步、GC。每个入口可到 canonical `/docs/...`；模块页提供当前 reference、源码、合同以及“已采纳／本次提案／历史记录”标记。新手可顺序读，熟悉 Lisp 的读者可直接跳到 tradeoff。

### 3.4 生态

| 分组 | 条目 | 每条必须写 |
| --- | --- | --- |
| 库 | std／Numa／Rill／Loom／learning | 用途、成熟度、目标 profile、真实最小使用路径、API／源码来源 |
| 工具 | CLI／REPL／LSP／formatter／MCP 等 | 真实可用命令、发行需求、支持平台；候选命令标 Planned |
| 嵌入与互操作 | 宿主嵌入、原生 QuickJS、browser bridge、后续 adapter | 入站／出站／进程／制品分开；第三方库样板和授权需求 |
| 独立应用 | GROIZ 等真实消费者 | 独立仓库／项目身份、实际入口与版本来源；不把应用业务算作 core |

路线图和支持矩阵在这里聚合；目录存在不代表包可独立安装，`require` 不代表包管理已经完成。GROIZ 使用外部项目链接并明确独立性，不把网站站点根下的虚构 `/groiz/` 当应用入口。

## 4. 三条学习路径

路径不是新课程引擎，只是现有页面上的导航数据与练习组织。所有节点都包含前置、目标、练习环境、当前参考和下一步；尚无能力的练习标记“等待工作包”，不给假运行按钮。

| 路径／节点 | 前置 | 学习目标与练习 | 当前参考 | 下一步 |
| --- | --- | --- | --- | --- |
| 初学者 1：表达式 | 无 | 运行求和并把最后加数改为 4，输出 `7`；Browser 需 W02 实跑 | language-reference、book 入门 | 绑定／函数 |
| 初学者 2：绑定／函数 | 表达式 | 自包含定义与调用，观察会话重置；从现行语法选例 | language-reference | 集合 |
| 初学者 3：集合 | 函数 | 构造、查询、变换集合并观察值类别 | language-reference、std API | 错误 |
| 初学者 4：错误 | 函数／集合 | 制造未定义符号，读来源并修正；错误不隐式回滚 | feature-matrix、错误参考 | 模块 |
| 初学者 5：模块 | 绑定／错误 | 在真实 CLI 演示 require 与当前导入规则，不虚构包安装 | language-reference | CLI 小程序 |
| 初学者 6：CLI 小程序 | 模块 | 运行带输出的小程序，说明路径／profile／权限；不借隐藏会话定义 | CLI usage、std API | 任务指南／生态 |
| Lisp 用户 1：宏／阶段 | 函数与 datum | 比较 AST 调用展开与编译阶段，核对一个跨模块例 | language-reference、toolchain 合同 | ZOS／协议 |
| Lisp 用户 2：ZOS／协议 | 宏基础 | 现有 subset 的方法选择与扩展；非完整 MOP | ZOS 参考、zos/gf.rs | condition/restart |
| Lisp 用户 3：condition/restart | 动态调用 | 用已有同步合同展示选择恢复，不声称远程现场恢复 | AI 交互设计、feature-matrix | 宿主边界 |
| Lisp 用户 4：宿主边界 | 错误／恢复 | 对照 portable 与 native 能力；无能力时观察拒绝 | harness／IO 评审 | 设计模块／FFI |
| 嵌入者 1：值／句柄 | 会写基本程序 | 区分值复制、对象身份、realm 和句柄有效期 | value.rs、JS interop 样例 | 预算／能力 |
| 嵌入者 2：预算／能力 | 句柄 | 由可信宿主授予并观察拒绝，不让用户源码扩大 grant | harness.rs、feature-matrix | FFI |
| 嵌入者 3：FFI | 值／权限 | 原生 QuickJS 精确整数与 callback；真实库样板等待 F01 | examples/interop/js.zio | 资源与取消 |
| 嵌入者 4：资源／取消 | FFI／错误 | 当前 checkpoint 与阻塞限制分开；Scope/Task 练习等待 I03/A01 | IO 评审、ADR-014/015 | GROIZ 消费 |
| 嵌入者 5：GROIZ 实例 | 宿主装配 | 记录 ZIO_ROOT/ZIO_BIN 与 launcher grants，分别验收 Zio／native 入口 | GROIZ README、tools/groiz | 生态／独立应用 |

这里的文件名是选材锚点，不是新写的函数或命令。W02 作者负责把节点连接到当前实际页面／API，并提交对应 profile 的输出，不将本表当作练习已经可运行的证明。

## 5. 设计模块统一模板与指定示范主题

每个模块按以下顺序写：**问题 → 最小例子 → 执行／对象关系图 → 当前实现 → 设计理由 → 收益与代价 → 具名语言机制比较 → 宿主限制 → 已采纳／提案状态 → 下一步阅读**。图只表达真实依赖／状态／对象关系，不画装饰性模块方框。比较只谈具体机制，不做语言排名或未经测量的性能断言。

### 示例主题一：整数精度与跨 JS 边界

- 问题：`9007199254740993` 不能先经过 JS Number 再假装精确传回。
- 最小例：语言整数比较以及 `examples/interop/js.zio` 的 exact bigint；使用该真实样例，不另造未经确认的 bridge 函数签名。
- 对象／执行图需区分 Zio i64、QuickJS BigInt、opaque object handle 与 realm；不要把 JS BigInt 画成 Zio 已有完整 BigInt 数值塔。
- 当前理由／代价：bridge 保留 i64 精度，但宿主转换、非有限值、对象身份与 Promise 不隐式 await 都是边界。
- 状态：现有 native 样例本轮输出 `exact bigint: 9007199254740993`；browser 对应行为须分别运行，不能直接继承该结果。
- 下一步：数值／equal/hash 规格 L01，真实第三方库 profile F01。

### 示例主题二：错误恢复与资源释放

- 问题：从 condition 恢复、非局部退出、取消时，资源究竟何时关闭，谁保留原错误。
- 最小例：先引用当前同步 condition/restart／cleanup 合同，再把拟议 Scope 记法放在明确不可执行区域；不宣称 `with-open` 等候选已完成。
- 关系图需区分动态 handler/restart 现场、外部资源 owner、Task 与堆 roots；GC 不是及时 close 的保证。
- 比较引用 [Common Lisp 条件系统](https://www.lispworks.com/documentation/HyperSpec/Body/09_a.htm)和 [Racket custodian](https://docs.racket-lang.org/reference/custodians.html)，指出恢复、资源管理与能力授权是不同维度。
- 状态：当前同步合同与本次 I03/A01 建议分开；远程恢复与 evented IO 不是这篇示例的现状。
- 下一步：I03 关闭失败优先级、A01 子任务退出与取消；不借“重新运行”冒充原现场恢复。

## 6. 交互文档的会话与宿主合同

| 动作／情形 | 采用现有语义 | 教学提示 |
| --- | --- | --- |
| 载入例子 | 填编辑器，不自动执行 | 显示环境与前置，允许先编辑 |
| 正常执行 | 页内 Worker 会话保留定义 | 不暗示跨页面、Playground 或 CLI 共用定义 |
| 求值错误 | 会话保留，可能已有部分副作用 | 修正后可继续，但不是事务回滚 |
| 停止／超时 | terminate Worker，定义丢弃 | 下一次运行新建引擎，不宣称语言级协作取消 |
| 重置 | 丢弃会话，保留编辑器内容 | 重跑需要包含依赖定义 |
| 首次加载失败 | 延迟加载，可重试；已有 15 秒加载时限 | 清晰区分引擎加载与程序执行失败 |
| 执行上限 | 当前执行时限选择 1–5 秒，源码 64 KiB；沿用 worker 输出截断 | 输出区域说明截断，不制造完整结果假象 |

使用现有 `data-zio-example`、`data-zio-no-exec`、`data-zio-signature` 约定；规划语法、签名与 native-only 代码不自动增强为可运行块。`[section]/[...slug].astro` 现在只对指定文档区域默认增强，不能以为所有 Markdown 代码都已可执行。

首批练习自包含。若后续例依赖前一步定义，必须标前置并提供依赖源码、说明共享会话范围；重置后不应留下无法解释的失败。native 文件、process、外部服务示例只给真实 CLI 命令和授权说明，不挂浏览器假运行按钮。

Worker 是响应性与可终止边界，不是安全沙箱。Worker 里的 JS 能力与无 FS/network/process 授权的原生 QuickJS realm 不等价；不在浏览器示例中承诺“任意不可信代码安全运行”。

可访问性最低要求：导航和编辑器有可见焦点，按钮有可读名称，执行状态／错误可感知，移动端能操作停止和重置；主题颜色复用 token，不能仅靠颜色区分状态。

## 7. 后续实施文件所有权与顺序

| 工作包 | 主要锚点／可写范围 | 验收交接 |
| --- | --- | --- |
| W01 导航与首页整合 | `Base.astro` 的 links/AREA_PREFIXES、`index.astro`；design/ecosystem content 入口、DocNav／doc-tree.mjs | 四顶层项和工具入口，旧深链保留；不改运行时／Worker 协议 |
| W02 内容与执行体验 | 先写九模块内容和三路径，复用 DocExecution；必要时独占 `doc-execution.ts`／`doc-worker.ts`／执行标记修改 | 浏览器练习实跑记录；旧会话合同不可被文案无声改变 |
| 集成者 | 路由、共享导航数据、构建和浏览器验收 | 核对 BASE_URL、搜索、主题、旧 URL 和内容链接 |

W01／W02 共享导航、路由或 Worker 文件时不同时编辑：由一个集成 owner 修改。内容作者可在 W01 确定导航契约后并行写不同模块；同一个 canonical reference 不可各复制一份。与语言／IO agent 的接口是“当前行为＋profile＋示例输出”，不是网站自行定义新语义。

## 8. 可执行验收（未来开发，不是本轮通过记录）

1. `bun run build` 完成 Astro 与 Pagefind；页面在 BASE_URL 部署配置下可达，旧 docs/book/API 深链不失效。
2. 390px／1440px、明／暗主题检查四导航、移动侧栏、TOC、搜索、表格与编辑器。页面无横向溢出，代码内部滚动可接受。
3. 从主页进入首课，把 `(+ 1 2 3)` 改成 `(+ 1 2 4)`，stdout 为 `7`；载入不自动运行。
4. 制造未定义符号，观察错误并恢复正常程序；定义是否保留与 UI 提示一致。
5. 在隔离 Worker 运行不会结束的程序，停止／超时后页面仍可操作，重跑正常程序成功；重置后旧定义不可见。
6. native／Planned 例无假运行入口；所有新练习标宿主／前置／预期输出，签名不会变成练习。
7. Design 九模块与三路径可导航，已采纳／提案／历史状态明确；Ecosystem 条目有来源、profile 与真实消费说明。

本轮只发布本文、IO 评审和两份更新后的 canonical 文档；`/design/`、`/ecosystem/` 的实际新页面和导航变更留给后续 W01，不在本次声明已上线。
