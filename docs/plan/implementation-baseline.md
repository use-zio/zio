# 实现基线与证据边界

本页按子系统指向可核对的实现和合同。实施顺序见[架构复位计划](architecture-reset.md#8-阶段计划)，实跑与发行事实分别见[特性矩阵](feature-matrix.md)和[发行](release.md)。

| 子系统 | 源码与合同行为 | 本阶段缺口 |
| --- | --- | --- |
| 执行 | CLI 脚本走字节码 VM；核心仍含 AST 引导与 Zio 元循环。镜像路径见 [CLI](../../langs/cli/src/commands.rs)。 | 统一 image、动态评估和 hooks 的权威执行路径（R01）。 |
| 语言 | [Lisp-2](../../langs/core/tests/lisp2_contract.rs)和[多值](../../langs/core/tests/multiple_values_contract.rs)已有合同；正式语义见 [ADR](../design/adrs.org)。 | 先冻结命名空间迁移、返回协议和数据字面量（P00），再改 ABI 与表面（L01–L05）。 |
| 分发包 | `zio pkg` 使用 `zio.pkg`；[合同测试](../../langs/cli/tests/package_manager_contract.rs)覆盖确定性归档、caret 约束、清单与锁对账、缓存信任链、`package.zio` 校验与打包及 target 声明。 | 跨 target 产物记录、包间依赖、官方 registry 发布。 |
| 站点与镜像 | [Zio SSR 应用](../../apps/server/README.md)和[部署配置](../../docker-compose.dokploy.yml)定义请求入口；容器使用应用型 `.zioge`。资产管线见 [build-assets.mjs](../../apps/site/scripts/build-assets.mjs)。 | 已完成 SSR 浏览器验收；Astro 构建期已退役（C02），站点入口只剩 SSR 与 Bun 资产管线。Web、Explorer、Debugger 按 W01–E02 的依赖推进。 |

## 0.7.3 基线复验

本轮环境未接入 Paca，工作状态和验收证据记录在仓库内。

2026-11-26，Linux x86_64，Rust 1.98.1，基于 `06f80610` 的工作区改动。

- 站点依赖使用 `bun install --frozen-lockfile` 安装。资产重建后，`node apps/site/scripts/check-build-info.mjs` 的十项身份检查全部通过。
- npm 包布局及 npm、站点构建身份的三个 Node 测试文件合计 23 项通过。
- `bash tools/build-wasm.sh` 重建 WASM。Node 加载该产物，验证版本是 0.7.3，且 `(* 6 7)` 返回 `42`、`(/ 3 2)` 返回 `3/2`。
- `tools/build-site-zioge.sh` 将 128 个站点资源打入应用镜像。用 Chromium 151 验收导航、主题、语法和函数参考、地图、Playground 的 WASM 执行、搜索、实验 API 及无 JavaScript 的实验表单。修复地图搜索的 Cytoscape 邻域调用后重建镜像，16 项全部通过，搜索命中能调整视野，浏览器无脚本错误。
- `cargo build --locked -p zio-cli` 无警告，`RUSTFLAGS='-D warnings' cargo check --locked --workspace --all-targets` 通过。默认特性下 13 个 Python 绑定合同通过，宿主的传输、provider、挂载和 HTTP IO 共 41 个合同通过。修正 CPU 与内存上限用例的启动条件后，Runner 的 17 个合同全部通过。CLI 的 let lint、镜像生命周期与 MCP 合计 34 个定向合同通过。
- `tools/project-status.sh --check` 通过，核对了项目状态快照及特性矩阵的证据链接。站点打包脚本从仓库根目录接受相对 CLI、资源目录和输出路径，已用实际镜像复验。
- 本地原生安装树从仓库外运行独立脚本，返回 `42`。安装清单与 CLI 版本、提交、ref、时间一致，94 个组件的字节数和 SHA-256 全部匹配。发行任务固定使用从标签解析出的提交，已验证本地决策脚本接受 `v0.7.3` 和 `refs/tags/v0.7.3`，拒绝版本不匹配的标签。LSP 会话探针通过。
- 七份旧性能基线移至[性能档案](../../benchmarks/history/README.md)，归档逐字节核对。性能记录器合同覆盖启动失败、结果不符和计时失败，三种情况均未生成样本文件。
- 同一工具链的 `cargo fmt --all -- --check` 在基线提交已失败，涉及 79 个文件。全仓格式整理可独立验收。
- CI 的 Clippy 命令以 `-D warnings` 通过。首轮 Rust 全量门的四个自举合同通过，其中包括编译器自举固定点。该轮在修正前的两个 Runner 用例处停止。随后 `cargo test --locked -p zio-host --all-features` 的 83 项通过，包含修正后的 Runner 和传输合同；首轮未执行的其余 workspace crate 另行复验，53 项通过。第二轮 workspace 的 1,220 项执行测试通过，其中四个自举合同用时 4,064 秒。该轮在 doctest 阶段因 rustdoc 找不到 `serde`、`wasm_bindgen` 依赖而退出。随后单独运行 `cargo test --locked -p zio-core --all-features --doc` 成功，该 crate 无 doctest。整条门仍未在同一轮内跑完。本轮复盘发现阻断点不是依赖解析，而是 `example_contract` 里 `pkg-registry.zio` 对空索引的 C12 判定（见下文 registry 模板段落），不是依赖解析。修好该状态缺口后，同一轮全量门通过：`cargo test --locked --workspace --all-features --exclude zio-lang` 的 98 个测试二进制共 1,253 项通过、零失败，其中四个自举合同用时 3,647 秒；`cargo test --locked -p zio-lang` 的 13 项通过。

## P02 包管理合同

`cargo test --locked -p zio-cli --test package_manager_contract` 的 13 项通过。同内容跨时间戳、目录创建顺序和普通读写权限变化可重现归档字节，归档含单份 `PACK.zio`，安装后仍可运行入口。无约束 `add` 在清单中记录 caret，锁文件记录精确版本和 SHA-256。普通安装补全缺失依赖并清除孤立锁定项，保留仍符合约束的版本。冻结模式在漂移时拒绝安装，已存在的空锁可匹配空清单。解析失败保留原锁文件。

`require` 加载的模块按自身目录解析相对 `load`，与独立脚本一致。回归合同先复现从工作目录误读，再验证修复；runtime 与 VM loader 合计 37 项通过。随后重建了浏览器 WASM，并通过十项站点身份检查。

## P03 本地 registry 验收

`tools/build-registry-packs.sh --smoke-install` 从仓库外以相对路径调用，用真实 CLI 生成并安装 `zio/rill`、`zio/numa` 及 Linux x86_64 的 `zio/mcp`。三份归档的实际 SHA-256 与索引一致。切换到不存在的 registry 后，`pkg install --offline --frozen` 通过。安装后的 Rill 命令表有 11 项，Numa 求和得到 32，`zio mcp` 初始化返回协议 `2025-06-18`。仅生成通用源包的调用也通过。仓库内尚未发布 pack，提交的 `registry/packs.zio` 带 `:template true`，校验器按模板打印 `registry ok: 0 packs … (template: no published packs yet)`；不带该标记的空索引仍以 C12 失败，生成的索引带 `:template` 则被构建脚本拒绝。GitHub 发布与其他目标的原生产物仍待发行验证。

`Dockerfile.zio-site` 从当前 submodule 工作区构建通过。容器的首页、下载页和两个 JS 资产返回 HTTP 200。首页和下载页的提交链接与传入的 `06f80610f0e3abc5b7fa9f41a8c6d02779a4f34f` 一致，首页资产使用同一提交前缀，构建资产采用传入的 UTC 时间。

## P01 声明校验

`zio pkg check [path]` 从源文件读取带位置的语法节点，路径可以是声明文件或包含 `package.zio` 的包目录，由 [Zio 校验器](../../libs/pkg/manifest.zio) 按声明位置和参数类型判断。仓库外的 CLI 合同通过，覆盖包和目标声明、带作用域的 npm 引用、PyPI 引用、`numa` 短名、npm 声明简写和带行列的失败诊断。清单内尝试写文件的表达式被拒绝。普通语言 reader 的十项 dispatch 合同另行通过。`pkg install` 和 `pkg add` 继续读取 `zio.pkg`，清单迁移随 P06 推进。

## P06 rill 试点

[`libs/rill/package.zio`](../../libs/rill/package.zio) 是第一个用作者清单定义的包：`(module rill.cli (source "cli.zio"))` 与 `(target script …)` 由 `zio pkg check` 校验，`zio pkg pack libs/rill` 据其生成分发清单 `PACK.zio` 并把模块放到 `zio/rill/cli.zio`。同一目录两次打包字节相同；归档只含 `PACK.zio` 与 `zio/rill/cli.zio`，`package.zio` 不进归档。以 `zio/rill` 身份写入本地索引后 `pkg add zio/rill@^0.5`，缓存落在 `packs/zio/rill/0.5.0/zio/rill/cli.zio`，`(require :zio.rill.cli :refer [rill-grove-spec])` 解析成功并返回 11 条命令。缺少版本声明或声明的源文件不存在时，打包在写出归档之前失败。以该索引安装后，`zio.lock` 记录 `zio/rill 0.5.0` 与归档 SHA-256，`ZIO_REGISTRY` 指向不存在的路径时 `zio pkg install --frozen --offline` 仍打印 `cached`，`zio pkg verify` 打印 `ok`；`(require :zio.rill.cli)` 在隔离的 `ZIO_HOME` 中解析成功。Rust 模块名推导见 [`package_manifest.rs`](../../langs/cli/src/package_manifest.rs) 的 `pack_source`。旧入口命令与 `PACK.zio` 归档格式保持不变；清单迁移的兼容方式由此固定。`cargo test --locked -p zio-cli --test package_manager_contract` 的 22 项通过。

## C02 Astro 构建期退役

浏览器验收后删除了构建期页面与其中间层：`astro.config.mjs`、`src/pages/**`（20 个）、 `src/layouts/Base.astro`、五个 `src/components/*.astro`、`src/content.config.ts`，以及零引用的 `src/lib/doc-tree.mjs`、`src/lib/org-loader.mjs`、`scripts/check-links.mjs`、`apps/site/Dockerfile`、根 `Dockerfile`、根 `nginx.conf`、`package-lock.json`；`astro`、`@astrojs/mdx`、`hast-util-to-string`、`pagefind` 依赖与 `dev`/`preview` 脚本一并移除，`bun.lock` 重生成。保留的是请求期资产管线（[build-assets.mjs](../../apps/site/scripts/build-assets.mjs)）、SSR 应用与 `content/` 语料。

页脚身份合同原本读 `Base.astro`，现在改为对照真正渲染页脚的 [`apps/server/html.zio`](../../apps/server/html.zio)：`(not (= ref "dev"))`、`(not (= commit "dev"))`、`(not (= build-time "dev"))` 三处显式比较必须落在 `html--provenance` 到 `html--site-page` 之间，且三行都不能退回真值判断。

复验：`bun install --frozen-lockfile` 无改动；`bun scripts/build-assets.mjs` 通过；`node --test src/lib/build-info.test.mjs` 12 项通过；`node apps/site/scripts/check-build-info.mjs` 十项通过；`node apps/server/selfcheck.mjs` 55 项通过、零跳过零失败；`tools/build-site-zioge.sh` 仍打包 128 个 dist 文件（清单与退役前逐一相等）加 `manifest.zio`、`snapshot/graph.json` 两项打包元数据，产物字节数与退役前一致（3147805）。请求期代码已无 `astro`、`Base.astro`、`pagefind` 引用，仅 `apps/server/html.zio`、`site.zio` 保留“与原 Astro 页面同形”的出处注释。退役后按 C10 参数重建 `Dockerfile.zio-site` 镜像成功（45 步），容器内 `/`、`/download`、`/_assets/site-entry.js`、`/data/site-build-info.json` 均返回 200，首页展示提交 `06f80610f0e3abc5b7fa9f41a8c6d02779a4f34f`、分支 `main` 与构建时间 `2026-11-25T14:30:32Z`；`/map/`、`/reference/`、`/blocks/`、`/playground/`、`/roadmap/`、`/tools/`、`/agent/`、`/search` 这些原 Astro 路由全部由 SSR 返回 200。

## L03 多值合同

条件测试中的次值曾进入所选分支的返回值。新增合同复现该问题后，AST、元解释器和 VM 都在选择分支时消费测试值。现有处理器及续体用例改为比较完整结果。`cargo test --locked -p zio-core --test multiple_values_contract` 的 21 项通过。显式调用 ABI 仍待实施。

阶段开始前的命令、结果和环境边界见[架构复位审计](architecture-reset.md#附录-a2026-11-26-实测记录071-checkout)。旧实现判断及其证据见[历史基线](history/implementation-baseline-2026-11.md)。
