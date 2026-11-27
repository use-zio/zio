# 可执行工作包

目标：从[基线](implementation-baseline-2026-11.md)接续实现[七项目标](roadmap-2026-11.md)，不重建已有机制。技术栈：现有 Rust workspace、Zio 工具链／库、shell 验收脚本及 Astro/WASM 站点；保持 `langs / libs / contribs / apps` 归属。

后续 agent 按包执行：读取输入 → 核对实际文件与影响 → 先增加针对缺口的失败行为合同 → 最小完整实现 → 迁移所有调用／示例 → 实跑验收 → 追加矩阵证据。[2026-11-08 审核整改另立 AR 系列](audit-remediation.md)（AR-01~09，三批次），与本文 WP 路线并行编号。本文是实施合同，不在文档中预造尚不存在的公开 API。标明“新增”的测试文件是该包必须交付的目标，不是声称当前已有或已通过。若设计阶段产生新语法／公开签名，先将取舍写入 ADR 并明确采纳，再编写实现；不能以测试接受任意行为绕过设计。

下列 runtime 命令均从仓库根目录执行，是**后续验收要求，不表示本轮已运行**；WP-00 的文档集成实际结果单独见[重整记录](documentation-reorganization.md#本轮集成记录)。成功项须退出 0 且校验具体值／错误／副作用，拒绝项由测试断言非成功类别和来源；不得仅以进程未崩溃或测试数量作为验收。最终统一回归按根 AGENTS 执行。每包产出均含更新后的 `plan/feature-matrix.md`、相关语法示例与设计阐述（只修改受影响内容），记录环境、revision、profile、命令、退出码、结果和未测边界。paca 未挂载，不给任何包伪造在线状态。

## WP-00：语言合同与文档职责切换

- **输入设计**：[语言地图](../../design/language-map.org)、[架构](../../design/zio-architecture.org)、[ADR](../../design/adrs.org)、[本轮重整合同](documentation-reorganization.md)。历史 D01–D30、旧 ADR 与旧 specs 只作取舍来源。
- **目标文件**：根 `README.md`／`AGENTS.md`、`langs/AGENTS.md`（若当前仓库存在）、`docs/` 设计、`book/` 语法、`blog/` 阐述、本目录、`apps/site/` 内容集合／页面／导航、`tools/project-status.sh` 及引用这些路径的 Docker／站点装配。由一个集成 owner 处理全仓链接。
- **真实前置**：用户已授权四类文档分工与七项目标；不等待任何 runtime 工作包。
- **行为验收**：在 `apps/site` 执行 `bun run build`；根目录执行 `bash tools/project-status.sh --check`。另按重整合同逐项校验文件映射、历史全文与链接锚点，并在真实浏览器访问 docs/book/blog/plan 和移动端导航；构建成功不代替链接和内容核验。已跑过的语法例子若未改语义仍需本次指定 smoke 记录，旧实跑不能冒充新验收。
- **产出／不做**：语言定义与实施分离，ADR 无进度表，历史完整可追溯；不改 runtime、不提交、不把建议当全部采纳。各文档单独改完不等于完成站点、链接与装配的集成验收。

## WP-01：数值输入与精确边界

- **输入设计**：[语言地图](../../design/language-map.org)、[执行合同](../../design/eval-pipeline.org)、[ADR](../../design/adrs.org) 的数值／相等性决定；语法基准见 [book](design/language-reference.md)。
- **目标文件**：`langs/core/src/reader/reader.rs`、`langs/core/assets/interpreter/reader.zio`、`langs/core/src/{value.rs,sexp.rs}`、`builtins/{numeric,predicates,json}.rs`、编译器常量处理、`src/vm/{convert,wire}.rs`、`src/image/` 的值编码及相应 FFI 值边界；复用 `runtime_contract.rs`、`syntax_atom_contract.rs`、`toolchain_contract.rs`、`image_contract.rs`，新增 `langs/core/tests/numeric_boundary_contract.rs`。
- **真实前置**：WP-00 对应数值策略可实施。若仅确认精确性目标而未选择超界输入行为，先在 ADR 定下“精确表示或显式拒绝”，再实现；不需要 GC。完整数值塔扩展只实现已采纳部分。
- **行为验收命令**：`cargo test -p zio-core --test numeric_boundary_contract`；`cargo test -p zio-core --test runtime_contract`；`cargo test -p zio-core --test toolchain_contract`；`cargo test -p zio-core --test self_hosting`。新合同覆盖 `2^53±1`、i64 两端及越界相邻整数、checked 溢出、除零和最小负数除 -1、整数／浮点比较两种顺序、读→编译→wire→VM→image 保值或明确拒绝。新增类型时还要跑 image 和实际 FFI 适配器合同，不能只测 Rust reader。
- **产出／不做**：无静默 literal 失真，失败带原始 span；不同 profile 对不支持数值显式拒绝。不得用字符串兜底或近似 float 伪装任意精度，不顺手采纳未经决策的新字面量／运算符。

## WP-02：编译器环境隔离

- **输入设计**：[编译／阶段合同](../../design/eval-pipeline.org)、[架构](../../design/zio-architecture.org)、[ADR](../../design/adrs.org) 的唯一 VM 权威与阶段边界。
- **目标文件**：`langs/core/src/vm/{loader,frontend}.rs`、`src/{bootstrap,context,env}.rs`、`src/special/module_forms.rs`、`langs/core/assets/compiler/`，扩展 `tests/vm_loader_contract.rs`、`toolchain_contract.rs`、`self_hosting.rs`。
- **真实前置**：保留逐 form 装载语义；不依赖 GC、完整 continuation 或新 package。先明确编译器私有依赖与用户宏必须读取的环境分别是什么。
- **行为验收命令**：`cargo test -p zio-core --test vm_loader_contract`；`cargo test -p zio-core --test toolchain_contract`；`cargo test -p zio-core --test self_hosting`；`cargo run -p zio-cli -- self-build --verify`。测试需让用户模块以 `:refer` 提供 `get`／`map` 等现有保留名，并验证用户自己的调用采用用户绑定，后续编译仍正确；分别覆盖两个装载单元、同文件前定义后使用的宏、require、error span、失败后继续编译和有限 fuel 下宏终止。固定点比较规范化完整字节并校验已知结果。
- **产出／不做**：私有编译器环境不受用户绑定污染，删除被替代的 `COMPILER_RESERVED` 与旧拒绝专用断言；不扩充保留名名单，不改变 compile-file 合同或恢复 AST 生产回退。

## WP-03：测量入口可信化

- **输入设计**：[测量合同](../benchmarks.md)、[执行合同](../../design/eval-pipeline.org)。
- **目标文件**：`tools/bench.sh`、`tools/record-ast-baseline.sh`、`tools/test-record-ast-baseline.sh`、`langs/core/benches/zio_bench.rs`、`benchmarks/README.md`／结果元数据；按执行语义改名 recorder 并一次迁移全部调用，不留假 AST alias。新增 `tools/test-benchmark-contract.sh` 作为统一入口验收。
- **真实前置**：知道实际 engine 和计时边界即可；不等 GC、数值塔或优化。当前工作区默认已是 VM，不能继续把默认 CLI 数据标 AST。
- **行为验收命令**：`bash tools/test-benchmark-contract.sh`；`cargo bench -p zio-core --bench zio_bench -- --test`；`bash tools/bench.sh`。新脚本对受控的非零退出、timeout、错误结果、缺少对照语言分别断言 failed／timed-out／invalid／skipped，不得产出成功耗时；实际基准要先验证本语言结果，再计时。Criterion 的 group 名／engine 元数据区分 Rust stage-0、完整生产 source、compile 和预编译 VM 执行。
- **产出／不做**：失败传播、结构化原始样本、真实 engine、统一时间窗和结果校验；保留旧 AST JSON 为历史，不改标签冒充 VM。该包不负责性能变快，不以最后一行 Done 作为成功。

## WP-04：增量编译与装载成本

- **输入设计**：[执行合同](../../design/eval-pipeline.org)、[ADR](../../design/adrs.org)、[测量合同](../benchmarks.md)。
- **目标文件**：`langs/core/src/vm/{loader,frontend,engine}.rs`、`langs/core/assets/compiler/`、`tests/vm_loader_contract.rs`、`benches/zio_bench.rs`，只根据 WP-03 数据选择实际热点。
- **真实前置**：WP-02 隔离合同与 WP-03 可信的冷／热／编译分项基线。若缓存宏展开或代码，必须先定源码 revision、宏／模块版本、编译环境与能力边界的失效键。
- **行为验收命令**：`cargo test -p zio-core --test vm_loader_contract`；`cargo test -p zio-core --test self_hosting`；`cargo bench -p zio-core --bench zio_bench`；`bash tools/bench.sh`。按 benchmarks 合同同机同 profile 比较原始样本，报告启动、编译、热执行和内存；测试 redefinition／宏变化／模块变化后不复用错误产物，报错仍指向正确 revision，跨宿主权限不因缓存穿透。
- **产出／不做**：有测量支持的具体改进、语义不退化和回归结果；不把逐 form 改成整文件预执行，不引入 JIT、第二套 compiler 或未经证据的大缓存框架。

## WP-05：VM 堆、roots 与资源生命周期

- **输入设计**：[架构](../../design/zio-architecture.org)、[ZOS](../../design/zos-spec.org)、[ADR](../../design/adrs.org) 的 VM 拥有堆／GC 决定。
- **目标文件**：`langs/core/src/{value,env,context}.rs`、`src/vm/{types,engine,convert}.rs`、`src/zos/`、`src/image/`、`src/harness.rs`、native JS owner／callback 接口；新增 `langs/core/tests/heap_lifecycle_contract.rs`，复用 image／harness 合同。
- **真实前置**：roots 表完整，涵盖 VM 栈、环境、闭包、常量、模块、宏、native callback、镜像装配和未来 continuation；选定首个 collector 策略及 native owner 的关闭责任。阶段 B 的正确性可并行完成，不要求先有 call/cc。
- **行为验收命令**：`cargo test -p zio-core --test heap_lifecycle_contract`；`cargo test -p zio-core --test image_contract`；`cargo test -p zio-core --test harness_contract`；`cargo test -p zio-js`；`cargo test -p zio-core --test self_hosting`。测试强制回收时递归闭包、共享和循环仍可达；移除 roots 后环与句柄确实释放；跨 VM／代次陈旧句柄拒绝；会话取消／关闭和恢复失败不遗留资源。长会话按 benchmarks 记录存活对象、RSS、句柄及暂停，不以 RSS 单指标断言泄漏。
- **产出／不做**：单一堆所有权、可观测回收和明确 owner API，所有调用一次迁移。不要求活动堆 GC 热切换，不把回收等同 Send/Sync，不以弱引用破坏闭包存活，不把不可逆外部 close 委托给不确定 finalizer。

## WP-06：完整 continuation 与恢复控制

- **输入设计**：[执行合同](../../design/eval-pipeline.org)、[探索与修改](../../design/ai-language-interaction.org)、[ADR](../../design/adrs.org) 的完整 call/cc／动态清理决定；历史 condition 合同仅作回归来源。
- **目标文件**：`langs/core/src/vm/{types,engine,wire}.rs`、`src/special/condition.rs`、`src/harness.rs`、`langs/mcp/src/main.rs`、Zio compiler 的控制形式；新增 `tests/continuation_contract.rs`，扩展 `vm_condition_contract.rs`、`harness_contract.rs` 与 MCP 合同。
- **真实前置**：WP-05；对 multi-shot、动态 handler／cleanup 重新进入、native 边界、会话关闭后的调用和预算归属有已采纳合同。远程句柄协议需另完成运行标识／版本／有效期的设计，不能拿本地 continuation 自动代表远程恢复。
- **行为验收命令**：`cargo test -p zio-core --test continuation_contract`；`cargo test -p zio-core --test vm_condition_contract`；`cargo test -p zio-core --test harness_contract`；`cargo test -p zio-mcp --test mcp_contract`。覆盖逃逸后重复调用、嵌套捕获、回收期间 continuation roots、动态清理进入／退出次序、错误 span、跨 owner／过期拒绝；远程部分用真实 stdio initialize/tools 往返暂停→恢复，并验证重复／取消后／关闭后拒绝及下一运行仍可用。
- **产出／不做**：完整本地语义与被声明支持的恢复协议端到端可用，不以 one-shot escape 冒充完整 call/cc；静态 image 不宣称保存活动执行栈，不自动承诺进程重启恢复。

## WP-07：语言 package 与符号身份

- **输入设计**：[ZOS](../../design/zos-spec.org)、[语言地图](../../design/language-map.org)、[ADR](../../design/adrs.org) 的 package 决定。
- **目标文件**：`langs/core/src/zos/package.rs`、`src/{value,env,module}.rs`、`src/special/module_forms.rs`、Rust/Zio reader 与 compiler、wire/image 编码；新增 `tests/package_contract.rs`，迁移 `langs/cli/tests/modules.rs` 和所有受影响库／语法工具。
- **真实前置**：WP-02；符号身份与导入导出／冲突／遮蔽、模块到 package 的迁移合同已采纳；涉及堆句柄的最终实现接 WP-05。不要求完整远程恢复。
- **行为验收命令**：`cargo test -p zio-core --test package_contract`；`cargo test -p zio-cli --test modules`；`cargo test -p zio-core --test image_contract`；`cargo test -p zio-core --test self_hosting`。覆盖同拼写不同 package、同身份跨编译／镜像恢复、未导出拒绝、重复导入冲突、别名、交互切换和宏阶段名称解析；迁移现有全部消费者后仍能运行。
- **产出／不做**：语言名称系统而非仅一个 Rust struct；不把依赖版本解析混在该包，不保留旧语法 shim，不凭 Common Lisp 习惯发明未定语法。

## WP-08：项目、依赖、锁定与离线安装

- **输入设计**：[架构](../../design/zio-architecture.org)、[ADR](../../design/adrs.org) 的包管理／版本方向；[历史生态需求](ecosystem-roadmap.md)只保留需求来源。
- **目标文件**：现有 `langs/cli/src/` 命令分发与 `langs/core/src/module.rs` 装载接口、`libs/rill/` 的消费样板；新增 `langs/cli/tests/package_manager_contract.rs`，配置／锁文件名由该包设计确定并在语法工具和文档中统一。
- **真实前置**：清单、版本约束、锁定内容身份、依赖冲突与授权根合同已采纳；解析／缓存可先于 GC。最终装载对接 WP-07，不能写两套互相冲突的名字解析。
- **行为验收命令**：`cargo test -p zio-cli --test package_manager_contract`；`cargo test -p zio-cli --test modules`。合同在临时项目、临时 HOME／缓存和真实本地包源运行已定下的 CLI：锁文件重装结果相同；断网命中缓存成功；缺包／校验失败／版本冲突明确失败；路径逃逸和 symlink 拒绝；安装一个现有真实 Zio 库并运行其函数。执行记录必须给出最终 CLI 命令和锁文件 hash，不仅测试 helper。
- **产出／不做**：可复现的新项目→安装→运行→升级流程及故障行为；不把 `load` 当包管理，不添加假 registry／空 resolver，不要求先建中央服务。

## WP-09：JS／Rust／Zig 双向高层 FFI

- **输入设计**：[架构](../../design/zio-architecture.org)、[ADR](../../design/adrs.org) 的双向边界；[历史引擎合同](specs/2026-10-19-zio-foreign-engine-adapter.md)是协议需求来源而非已发布 API。
- **目标文件**：`contribs/native/js/`、`libs/interop/`、`langs/core/src/{value,wasm}.rs`、CLI 适配装配；Rust／Zig 适配的新增文件由已冻结的 ABI／owner 合同确定，先输出具体文件映射再编码；复用 `zio-js` 合同并新增 `langs/cli/tests/ffi_profiles_contract.rs`。
- **真实前置**：值矩阵、精度／拒绝、错误／span、owner、callback、能力和版本协议已采纳；数值跨界接 WP-01；长期句柄／callback 接 WP-05。JS、Rust、Zig 各为可独立验收的 profile，不以全部完成作为开始任一项的前置。
- **行为验收命令**：`cargo test -p zio-js`；`cargo test -p zio-cli --test ffi_profiles_contract`；`cargo run -p zio-cli -- examples/interop/js.zio`。每个声称完成的语言必须有真实工具链构建的宿主／库，验证 Zio→外语和外语→Zio、回调、精确大整数、嵌套值、不支持值拒绝、类型化错误、跨 owner 拒绝、释放后拒绝和取消。记录 Rust/Zig/JS 引擎版本、完整构建／运行命令及产物，不能用 mock 响应替代。
- **产出／不做**：按已声明 profile 交付真实双向边界和用户可复现示例，不泄露整个 Zio 词法环境，不默认赋予文件／进程权限，不以 C ABI 名称本身冒充高层映射。Python/Go 后续适配复用协议，不替换 Zig 目标。

## WP-10：可组合 I/O、异步与非协作调用边界

- **输入设计**：[执行合同](../../design/eval-pipeline.org)、[架构](../../design/zio-architecture.org)、[ADR](../../design/adrs.org)；[旧 I/O 评审](specs/2026-11-02-composable-io-review.md)保留候选方案。
- **目标文件**：`langs/core/src/io.rs`、`src/builtins/{io,buffer,concurrency}.rs`、`src/harness.rs`、`libs/std/` 组合层及 `contribs/native/` 宿主适配；新增 `tests/io_lifecycle_contract.rs` 与 `tests/async_contract.rs`。
- **真实前置**：先明确文本／二进制、EOF、部分读写、owner/close、背压、调度／等待与取消合同；资源实现接 WP-05，若采用 continuation 驱动暂停再接 WP-06。禁止以 GC 或 Mutex 推断 `Value` 已线程安全。
- **行为验收命令**：`cargo test -p zio-core --test io_lifecycle_contract`；`cargo test -p zio-core --test async_contract`；`cargo test -p zio-core --test harness_contract`；`cargo test -p zio-mcp --test mcp_contract`。覆盖内存与真实宿主流的分块 UTF-8／二进制、EOF／空数据区分、close 幂等和错误后释放、背压；真实等待不得同步提前完成，取消后不再回调；非协作 native 调用以进程组终止并断言无遗留子进程，随后会话仍可用。
- **产出／不做**：实际端口／流组合和命名 async profile；旧 eager future 若保留仅按明确同步语义描述，不能拿重命名代替实现。不得用 no-op 隔离冒充平台支持，不把训练或应用调度政策塞进 core。

## WP-11：平台能力解耦与直接嵌入

- **输入设计**：[架构](../../design/zio-architecture.org)、[ADR](../../design/adrs.org)、[历史发行与嵌入方向](specs/2026-10-20-zio-distribution-targets-embedding.md)。
- **目标文件**：`langs/core/src/{bootstrap,harness,wasm}.rs`、`langs/cli/`、`contribs/native/` 平台宿主、`tools/install.sh`／WASM/WASI 构建脚本及 CI；新增 `langs/core/tests/embedding_contract.rs`，复用 bundle 合同。
- **真实前置**：每项先声明 OS+CPU+ABI+profile，嵌入生命周期接 WP-05，跨语言类型映射接 WP-09；现有平台解耦与短寿命调用不必等所有生态包。MCU 另先声明具体 board、std/no_std 约束与外设宿主。
- **行为验收命令**：`cargo test -p zio-core --test embedding_contract`；`cargo test -p zio-cli --test bundle_contract`；`bash tools/smoke-toolchain-artifacts.sh`。真实 Rust/JS 进程直接创建隔离／持久上下文、绑定、编译、调用、取消和释放，不经 CLI/MCP。Windows/macOS/Linux 各自记录实际安装运行与拒绝能力；browser 在真实浏览器、WASI 在固定 wasmtime 版本运行。嵌入式须记录交叉构建、烧录与实板值／外设、安全态／看门狗、Flash/RAM/堆栈和更新恢复证据，缺板不标实跑完成。
- **产出／不做**：按 profile 区分语言、工具链、I/O、隔离与嵌入支持；不以交叉编译代替运行，不要求 MCU 自编译，不承诺硬实时，不把 ESP32 称为 ARM。

## WP-12：完整开发发行与库消费闭包

- **输入设计**：[架构](../../design/zio-architecture.org)、[ADR](../../design/adrs.org)、[发行操作](../release.md)及 WP-08／09／11 实际声明支持的范围。
- **目标文件**：`tools/install.sh`、`npm/`、workspace 发布元数据、发布 workflow、`tools/smoke-toolchain-artifacts.sh` 与安装资源清单；复用现有 Numa/Rill（内置包），不新建同职库；Loom 已分离至 [use-zio/loom](https://github.com/use-zio/loom)，其发行归该仓库。
- **真实前置**：待发行范围的真实包／FFI／平台验收已具备，公共包名和可获取依赖核实；不会被未声明 MCU、所有 future 后端或 JIT 阻塞。
- **行为验收命令**：`ZIO_PROFILE=release bash tools/install.sh /tmp/zio-acceptance-install`（使用未存在的独立目录）；`bash tools/smoke-toolchain-artifacts.sh`；按最终发布清单执行 `cargo package`／npm pack 的实际包命令并记录。干净容器／机器无 checkout、无构建机路径、无 Rust SDK，验证 REPL、compile/build/image/self-build/fmt/lsp/mcp 的声明入口、文档／库／语法资源、离线消费和版本匹配。真实 registry 消费与本地 pack 分开；发布需要单独授权。
- **产出／不做**：同版本清单、少量真实可消费的公共包、支持矩阵和升级／拒绝证据；未发布的私有 path 依赖 facade 不算单公共 Rust 包，不通过空包／symlink 留兼容入口，不擅自发布。

## WP-13：AI 发现→执行→诊断→修复的消费闭环

- **输入设计**：[探索与受控修改](../../design/ai-language-interaction.org)、[执行合同](../../design/eval-pipeline.org)、[ADR](../../design/adrs.org)。
- **目标文件**：`langs/core/src/builtins/{query,query_metadata}.rs`、`src/harness.rs`、`langs/mcp/` 及现有 toolchain 示例；扩展 `query_contract.rs`、`harness_contract.rs`、`mcp_contract.rs`（agent 侧对接面在独立 loom 仓库，2026-11-09 分离）。
- **真实前置**：短会话可从已有查询／harness 开始；长期场景需 WP-05，活动恢复需 WP-06，真实 async／非协作调用需 WP-10。外部 Groiz 不作为核心完成前置。
- **行为验收命令**：`cargo test -p zio-core --test query_contract`；`cargo test -p zio-core --test harness_contract`；`cargo test -p zio-mcp --test mcp_contract`；`cargo run -p zio-cli -- examples/toolchain/query.zio`。真实 stdio 客户端发现 binding→读取签名与来源→提交一个可定位错误→根据结构化诊断修正→验证结果→取消／关闭；记录会话与运行 ID、输出／事件、错误类别和来源 revision。查询不得执行被查询对象，候选程序不得扩大 grant，MCP stdout 不混日志。
- **产出／不做**：人和 agent 共用语言语义、有限预算及真实修复样板；若接模型，记录模型版本、成本与失败归因，不以 mock 成功率代替真实模型，不把 Trace 宣称为确定性重放或自动采纳授权。

## WP-14：ZOS／MOP 与自举语义扩展

- **输入设计**：[ZOS](../../design/zos-spec.org)、[执行合同](../../design/eval-pipeline.org)、[ADR](../../design/adrs.org)。
- **目标文件**：`langs/core/src/zos/{class,gf,object,apply}.rs`、`langs/core/assets/compiler/`、`langs/core/assets/interpreter/`、`libs/std/{protocol,entity}.zio` 及对应语言源码；新增 `tests/zos_mop_contract.rs`，扩展 toolchain／self_hosting／image 合同。
- **真实前置**：只实现已采纳的元对象扩展点、方法组合／优先序、修改／缓存失效和版本绑定规则；对象长期身份接 WP-05，符号身份接 WP-07。不得把完整 MOP 的设计问题等同于重开词法作用域或动态类型。
- **行为验收命令**：`cargo test -p zio-core --test zos_mop_contract`；`cargo test -p zio-core --test toolchain_contract`；`cargo test -p zio-core --test image_contract`；`cargo test -p zio-core --test self_hosting`；`cargo run -p zio-cli -- self-build --verify`。覆盖多参数方法分派、冲突／无适用方法、声明支持的组合／扩展点、类／方法重定义后旧实例和缓存行为、镜像前后身份与来源；扩展语义同时经过生产 VM 与编译后的编译器，已知结果与 Stage 1/2/3 规范化字节同时校验。
- **产出／不做**：可用元对象合同和更多 Zio 实现的工具链模块；Rust 仅保留必要机制，不用已有 class 演示冒充完整 MOP，不引入第二权威执行器，不要求去掉全部 Rust。
