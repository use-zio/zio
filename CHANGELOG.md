# Changelog

本文件从 0.3.0 起维护；此前版本的历史见 `plan/release.md` 与 `plan/history/`。
语义变化以 docs/book 为准，本文件记录可观察差异与发布物。

## 0.1.0-rc.3 — 2026-12-23

从 `0.1.0-rc.2` 升至 `0.1.0-rc.3`，供多模块项目验证语法、宏作用域、效应返回和有界执行的修复。两个版本的 major.minor 均为 `0.1`，`.zioge` 的 `runtime_compatible` 检查保持兼容。要让旧源码使用新的编译语义，请按下列规则迁移并重新构建。

- **绑定与形参**　`let`、`let*`、`loop` 使用 `((x 1) (y 2))` 形式的绑定表。`loop` 允许多条表达式，`recur` 仍须在尾位。`defgeneric`、`defmethod` 和 `restart-case` 的参数表用圆括号，重启子句只接受固定数量的参数。
- **宏与闭包**　模块内 `defsyntax` 模板的自由名字按定义点解析，未声明的裸名会报错。需要调用方提供的值应通过宏参数传入。修正同名值和局部函数的独立捕获，保留 `defmacro` 的非卫生语义。
- **效应和泛型**　处理器返回完整多值序列，单值上下文不再残留附加值。同表、同限定符、同特化签名的重复方法在登记时报告双方来源。模块装载失败时撤回本次登记的方法。
- **有界执行**　通过 `--lib-dir` 显式提供模块根，模块装载与入口共享执行预算。输出保持 UTF-8 边界，报告实际步数，返回值编码失败时进程以非零状态退出。

## 0.1.0-rc.2 — 2026-12-22（分发产物命名收口：`@use-zio/zio`、`libzio`、`zio-wasm` 归档与移除 Python wheel）

- **移除 Python wheel 发行接入**：移除 `contribs/python/zio-lang/` PyO3 wheel crate 及其 CI / Release / `bump-version.sh` 同步点（保留语言内部 Python sidecar FFI 桥 `contribs/native/py/`），首版聚焦原生二进制、WASM 与 C SDK 核心产物。
- **npm 收口为唯一单包 `@use-zio/zio`**：退役旧个人 scope `@lszio/zio` CLI 下载壳与 `@lszio/zio-core` 双包分裂，统一为 `contribs/node/zio/` 下的官方 WebAssembly 引擎包 `@use-zio/zio`；原生 CLI 统一通过 GitHub Release 归档、`.deb`/`.rpm`、Homebrew、pacman 与 Guix 分发。
- **WASM 发行归档化**：`.github/workflows/release.yml` 将原先散铺的 5 个浏览器 WASM 文件统一打包为 `zio-wasm-<version>.tar.gz` 与 `zio-wasm-<version>.tar.gz.sha256`。
- **C 嵌入 SDK 统一命名为 `libzio`**：`contribs/native/c-embed` → `contribs/native/libzio`（crate `libzio`）、发行归档 `libzio-<version>-<target>.{tar.gz,zip}`、归档内静态库 `lib/libzio.a`（Windows 为 `lib/zio.lib`）、探针脚本 `tools/libzio-probe.sh` 与 `tools/libzio-archive-probe.sh`；版本化 C ABI 头文件 `include/zio.h` 保持不变。

## 0.1.0-rc.1 — 2026-12-22（首个 RC 候选版：语法/宏语义收敛、工作区重组、单一 `std`/`zdb` 与 Go 风格 Git 包管理）

- **语法、Reader 与宏系统收敛（TASK-26..29）**：
  - `Extent` 选项统一为 `:cleanup :once | :each`、`:reentry :allow | :deny`；单参数表禁止 `&optional` 与 `&key` 混用；`loop`/`defmethod` 支持多表达式隐式 `do`；向量解构统一 `&rest`；`with-file`/`with-open` 同时接受 `(...)` 与 `[...]`；`nth` 越界报错并支持第 3 参 `default`，`map` 保留集合种类，`str-join` 收紧为严格 2 参 `(str-join sep coll)`。
  - FFI 语法分离至独立 `#!` 前缀（`#!<tag[:delim] (params)?>...<!tag[:delim]>#` 与无白名单 `#!<tag>"..."`，首行首列保留 `#!/...` shebang）；拒绝空关键字 `:` / `::` / `::/` / `::alias/`；落盘一等 `Sexp::Set` 与有序 `Sexp::Map`，并补齐向后兼容的 ZBW1 指令（`SetN`/`QuasiSet`/`Constant::Set`）与重编 stdlib 字节码。
  - `defsyntax` 展开错误主 span 归调用点并附定义位；展开深度/步数预算（`1024`）覆盖 `macroexpand` / `eval` / `compiler.zio`；修复递归宏展开的 O(n²) 重复遍历瓶颈。
- **目录重组与瘦身发行（TASK-25）**：`cli`/`zioge`/`mcp`/`lsp` 迁入 `toolchain/`；站点后端合并至 `apps/site/server/`，`DESIGN.md` 归入 `apps/site/`，`Dockerfile.zio` 迁入 `contribs/packaging/docker/`；核心发行产物（`tools/package.sh core` 与 `release.yml`）瘦身为仅含运行时与内置 `libs/std/`，排除 `rill`/`numa`/`interop`/`zdb` 与旧静态 pack。
- **单一 `std`、`zdb` 与统一 `package.zio` 布局**：`libs/` 统一 `<pkg>/{package.zio, src/, tests/}`，一次性合并 `libs/zio/*` 与 `persistent`/`pipeline` 为单一内置 `libs/std/` 并支持 `zio build` 静态 `require` 闭包 tree-shaking；合并 `datalog` + `entity` + 面向 `DBDriver` 协议的 ORM 与 `sqlite`/`postgres` 适配器为官方独立包 `libs/zdb/`；全仓 10 个工作区/子包补齐 `package.zio`。
- **Go 风格全域名 Git 包管理与只读 Registry**：实现 `package.zio` + `zio.lock` schema 3 + 内容寻址缓存 `$ZIO_HOME/cache/pkg/<tree-sha256>/` + 本地短别名导入解析（源码零域名）；新增过渡期只读包发现应用 `apps/registry/`；同步收敛 `docs/design/` 与对外 `docs/book/` 文档。

## 0.1.0-alpha.6 — 2026-12-21（修复 `nfpm.yaml` `changelog` 字段导致 `.deb`/`.rpm` 打包失败）

- **Linux `.deb`/`.rpm` 打包**：移除 `contribs/packaging/nfpm.yaml` 中误填为 HTTP URL 的 `changelog` 字段（`nfpm` 将该字段视为本地 YAML 文件路径并执行 `stat`），已在本地使用 `nfpm` v2.41.2 实测产出 `zio_0.1.0~alpha.6_amd64.deb` 与 `zio-0.1.0~alpha.6-1.x86_64.rpm`。

## 0.1.0-alpha.5 — 2026-12-21（`.deb`/`.rpm` 打包模板渲染修复）

- **Linux `.deb`/`.rpm` 打包**：`.github/workflows/release.yml` 在调用 `nfpm package` 前将 `contribs/packaging/nfpm.yaml` 中的 `${ZIO_NFPM_*}` 占位符显式渲染到临时配置文件并校验无未展开占位符，修复 `nfpm` v2.41.2 未自动展开 `contents[].src` 环境变量导致 `glob failed` 的问题。

## 0.1.0-alpha.4 — 2026-12-21（Windows MSVC 外部 C 宿主探针修复）

- **Windows C 嵌入探针**：`tools/c-embed-probe.sh` 在生成 `build.bat` 时通过 `cygpath -w` 将 `vcvars64.bat` 路径转为原生 Windows 格式并校验调用返回值，修复 Windows CI 下 `cmd.exe` 无法识别 MSYS 路径导致找不到 `cl` 的问题。

## 0.1.0-alpha.3 — 2026-12-21（跨平台验收探针修复）

- **发布流水线与跨平台探针修复**：
  - **Windows 归档与路径校验**：`.github/workflows/release.yml` 使用 `Path.as_posix()` 统一校验 staged 树路径并改用 Python `zipfile` 生成标准 POSIX `/` 路径 `.zip`；`tools/c-embed-archive-probe.sh` 与 `tools/c-embed-probe.sh` 消除 Windows Python `\r` 尾随符并支持 `vswhere.exe` 自动定位 Visual Studio。
  - **Linux musl 链接自检**：修正 `release.yml` `link-check.c` 将非零 ABI 版本号误作 `main()` 退出码的问题（改为比对 `ZIO_EMBED_ABI_MAJOR`/`MINOR` 匹配返回 `0`）。
  - **Ubuntu 24.04 userns 验收**：`release.yml` 在执行 `cli-tool/run.sh` 前于受限 Runner 上关闭 `kernel.apparmor_restrict_unprivileged_userns`，使 `unshare` 与进程沙箱验收在 `ubuntu-latest` 正常执行。

## 0.1.0-alpha.2 — 2026-12-21（预发布流水线修复）

- **跨平台发布流水线修复**：
  - **Windows MSVC**：`contribs/native/host/src/providers/database.rs` 为 `postgres::config::Host::Unix` 匹配分支补充 `#[cfg(unix)]`，修复 Windows 目标编译失败。
  - **C 嵌入 SDK 独立构建**：`contribs/native/c-embed/Cargo.toml` 为 `zio-core` 显式启用 `json` feature，修复独立打包 `zio-c-embed` 加载 `.zioc` 制品时触发 `legacy JSON wire requires zio-core 'json' feature` 报错。
  - **Linux musl 静态链接**：`tools/build.sh` 为 `*-musl` 目标的 `libzio_embed.a` 合入 Rust `self-contained/libunwind.a` 并重建符号索引，避免 Ubuntu GCC 13+ 下 `musl-gcc` 回退到宿主 glibc `libgcc_eh.a` 触发 `_dl_find_object` 未定义符号。
  - **发布元数据脚本**：修复 `.github/workflows/release.yml` 内嵌 `node <<'JS'` 通道模板渲染块中误写 `#` 注释导致的 JS 语法错误。

## 0.1.0-alpha.1 — 2026-12-21（首个 v0.1.0 预发布版本）

- **版本跃迁与兼容说明（`0.0.1 → 0.1.0-alpha.1`）**：由开发基线 `0.0.1` 升级至首个 `v0.1.0` 预发布版本 `0.1.0-alpha.1`。因次版本号由 `0.0` 升至 `0.1`（`runtime_compatible` 要求同 `major.minor`）且标准库 prelude 与 `ZBW1` 制品已收敛更新，既有 `0.0.1` 产出的 `.zioge` / `.zioc` 制品不向后兼容，需使用 `0.1.0-alpha.1` 工具链从源码重新构建。
- **A1–A5 语言设计收敛与规范化**：
  - **VM 唯一权威面（A1）**：退役三面对账矩阵（`conformance_three_face_contract`、`FACE_GAPS`、`face_probe`、`evaluator.zio`、`meta_*_contract`），确立字节码 VM 为唯一权威语义面，Rust Stage-0 AST 仅保留最小冷启动子集，并在 Stage-0 引导期预展开控制宏。
  - **词法、数值与 Round-trip（A2）**：有限浮点 Display 保持类型（`1.0`、`-0.0`、`#c(3.0 0.0)`），字符串控制字符严格 round-trip；`reader.rs` 与 `reader.zio` 统一支持 `\0`/`\xNN`/`\u{...}` 并拒绝未知转义、溢出浮点字面量与空关键字 `:`。
  - **规范语法、相等性分层与 `handle` 宏化（A3）**：`defmacro` 统一为圆括号形参 + `&rest`；核心 prelude 仅保留 `eq?`/`=`/`==`，CL/Scheme 相等谓词分别迁入 `(shape cl)`（`libs/zio/shape/cl.zio`）与 `(shape scheme)`（`libs/zio/shape/scheme.zio`）；`handle` 重写为卫生 `defsyntax` 宏并移除 `%handle`；直接 `%` 包装宏全链路保留子表达式 span 与 `()`。
  - **ZOS 与会话隔离（A4）**：CLOS 自左向右多派发、`update-class` 级联子类 CPL 重算与缓存失效、拒绝畸形 `defmethod` 特化子、子类 `:arg` 覆盖父类别名、per-session `LayerRegistry`。
  - **脚本预算、`typecheck` 与诊断工具链（A5）**：普通脚本默认仅设递归深度上限（`100000`），`--step-limit` 与 `--timeout-ms` 可独立启用且不强制进入 bounded NDJSON 模式；`typecheck` 普通脚本默认 `:off`，`zio check`/`zio test`/REPL 默认 `:warn` 且不污染 stdout；CLI/MCP 主线程与会话线程配置 64 MiB 栈。
- **工程质量与预发布修复**：修复 32-bit `wasm32-wasip1` `ZStr`/`Arc<ListPair>` 静态断言与 `wasm.rs` `ZStr` 转换、为 `zio-wasi` 启用 `json` feature 修复 WASI bundle 解码、消除 `disk_queue_contract` 双车道并发竞态、清零全仓 `cargo fmt` 与 clippy 警告、同步 39 处 `.org` 可执行示例块、落地 Issue #93 Phase 1 随仓 Skill 与预发布 CI/打包模板（`.github/workflows/release.yml`、pacman `PKGBUILD.in`、`nfpm.yaml`）。
- **核心语义收敛与 `%` 内部原语清减（Cut 29–38）**：`special_form_handler` 收敛并锁定为 18 个规范核心特殊形式；`%` 内部原语精简清减；`sort` 与 `str-split`/`str-trim`/`str-replace` 迁入纯 Zio 字节码，`zio-core --no-default-features` 实现零 `serde_json` 依赖。
- **编译器、VM 热路径与 ABI/格式冻结（Cut 34–35、39–40）**：单值上下文省略冗余 `MvSeal` 并补充轻量常量折叠；向量 `map`/`reduce` 改用 O(1) 下标访问；ZOS 增加零分配直接分派快路径；VM 新增零克隆自尾调用快路径与同模块 `GlobalSlot` 缓存；冻结 `ZBW1` v1 字节码线格式、`.zioge` v1 容器版本与 semver 兼容门禁、以及 ADR-094 `include/zio.h` 基线守卫。
- **官方 Prelude、电池库分层与 FFI 范例（Cut 41–44）**：`toolchain/pkg/` 与 `toolchain/plugins/` 物理迁出 `libs/` 并以合同强制四层单向依赖；Prelude（`core.zio`）补齐 15 个高频组合子/集合/Map API 并重建规范标准库字节码；新增 `libs/README.md` 与 Layer 3 FFI 范例 `examples/interop/{rust-toml,py-pandas}/`。

## 0.0.1 — 2026-12-09

- **版本基线重置**：workspace、内部 crate 要求、两个 npm 包、Python crate 与构建身份统一为 `0.0.1`；`tools/bump-version.sh --check` 纳入快速门，版本变更只允许走专门 release MR，禁止普通 MR 直接改版本。
- **仓库瘦身**：移除 `docs/blog/` 与重复总纲，设计动机迁入 `docs/design/language-rationale.org`；清理无引用脚本与旧站点迁移工具。
- **语法审计**：新增 `docs/plan/syntax-audit.md`，以 63 个注册特殊形式对照规范/手册/实现，修正状态计数与手册重复层。
- **工程质量**：全仓 `cargo fmt` 与 clippy 清零；镜像入口补齐 keyword/rational/complex/set 根值；`just check` 259/259。
- **构建与发行**：`tools/install.sh` 拆为 `tools/build.sh`（编译）与 `tools/package.sh`（装配+manifest）；门禁收敛为 `check/ci/wasm/release/selfhost`；`release.yml` 单工作流按 `core/lsp/mcp` 组件轴发布。
- **产物与分发**：归档统一为 `<component>-<version>-<target>.<ext>`；打包模板迁入 `contribs/packaging/`（Homebrew、Guix、pacman、nfpm），首版支持三条社区渠道；`zio-lsp` 改为 Zio 自身构建，`zio-mcp` 保留 Rust bootstrap。

## 0.7.5 — 未发布

- **CI 止血与格式债销账**：`tools/project-status.sh` 去除 `rg` 强依赖（GitHub `ubuntu-latest` 未预装 `rg` 导致 `build and test` 门必挂）、`apps/site/scripts/check-build-info.mjs` 不再硬编码版本号（改与 `Cargo.toml` workspace version 对账，修 `0.7.4 ≠ 0.7.3` 漂移）；独立提交清零 74 个文件的 `cargo fmt` 历史债，`cargo fmt --all -- --check` 全仓 0 违规；清掉 3 处编译期警告。
- **测试提速（全仓回归 ~72 分钟 → ~1 分钟级）**：新增 `[profile.dev.package."*"] opt-level = 2` 与 `[profile.test]` 优化档；`langs/core/tests` 71 个测试文件在不改动路径的前提下由单二进制 `contracts` 统一链接（链接量降 ~70×，1,013 项合同 44.52s 跑完）；三面一致性套件并行化（`zio-core` >65s → 2.19s、`zio-cli` 64.44s → 0.69s，约 93×）；`self_hosting` 两条重型多阶段自举用例标 `#[ignore]`，由发布门 `--release -- --include-ignored` 显式运行。顺带修真实 GC 缺陷：`THREAD_HEAP` 包装为 `ThreadHeap(Rc<Heap>)`，线程退出 `Drop` 时主动收集，不再让线程退出后的 `env ↔ closure` 环引用永久钉住整堆。
- **直观测试工具**：`langs/core/examples/face_probe.rs`（单次输出 AST / Meta / VM 三面结构化 JSON）；`tools/test-report.mjs`（终端 ANSI 看板 + 自包含交互 HTML 报告，本轮 73 例覆盖 01–12 章：PASS 66 / GAP 1 / FAIL 0）；`tools/live-lab.mjs` + `live-lab.html`（本地离线浏览器「四面实验室」，并排跑 AST / Meta / VM / WASM 同题结果与全套四面矩阵）。
- **v0.8 地基五项 ADR 落地（三面合同全绿）**：**ADR-080** docstring 注释归附补齐 Meta / VM 两面（`documentation` / `set-documentation` 三面 14/14，WASM 实测通过）；**ADR-085** 类型层级与槽协议五态（`is-a` 唯一判定入口、未绑定槽读出 `uninitialized-binding`、`:initform` 构造期求值、`:initarg` 覆盖次序，`type_hierarchy_contract` 6/6）；**ADR-082** CFFI Tier1（`cffi.rs` 构建期桥、显式标量/串/缓冲/不透明句柄、`Boundary::CCallback` 入续体屏障，`cffi_contract` 9/9）；**ADR-083** module 合同冻结并闭合 meta `require` 两条 `FACE_GAPS` 挂账（模块面三面零分歧，`module_contract` 8/8）；**ADR-084** unbound-capability 解耦（`Capability::{Argv, Exit}` 并入 `CapabilitySet`，移除 `ScriptGrants`，缺权 fail-closed 报 `capability-denied`，`capability_contract` 6/6 + `script_grants_contract` 5/5）。`conformance` 三面套件扩至 73 例。
- **多平台发布工程**：`release.yml` 修复 crates.io 拓扑发布缺 `zio-proc` / `zio-py` 的必挂阻断（按依赖序 `zio-core → zio-proc → zio-js → zio-py → zio-host → zio-lsp → zio-wasi → zio-mcp → zio-cli`）；`wasm` 单 job 构建复用到 npm 与 GitHub Release；构建矩阵补齐 **Windows**（`x86_64-pc-windows-msvc` zip，对齐 `@lszio/zio` 的 `install.js`）、**musl 静态包**（x86_64 / aarch64）、Python wheel Windows；新增 `.deb` / `.rpm`（`packaging/nfpm.yaml`）、Homebrew Formula 自动生成（`packaging/homebrew/zio.rb.tmpl`）、Docker 多架构镜像（`linux/amd64,linux/arm64`）。`zio-proc` / `zio-host` 完成 `#[cfg(unix)]` Windows 适配（Unix 行为零回退）。
- **发布脚本**：`tools/bump-version.sh`（同步 workspace 版本、五条内部 crate 依赖要求、npm 两包、build-info 并支持 `--check`）与 `tools/release-check.sh`（版本同步 + status + fmt + build-info + WASM 探针 + `cargo package --list` 一键总检）。
- 仓库收口：移除 9 个废弃工作树与 8 个已合并分支（释放 ~52.5 GB），主力开发统一到 `zio/`；删除临时 `HANDOFF.md`。
- 迭代期全仓门实测：`cargo test --workspace` 1,513 项 Rust 测试 0 失败（含首次 `opt-level = 2` 冷编共 177s）、`zio-lang` Python 绑定、`lsp_probe`、`tools/release-check.sh` 全部通过。

## 0.7.4 — 未发布（已并入 0.7.5，无独立发行）

- **语言地基批次二语义内核十项落地**（提交 40e2035，2026-11-30）：**ADR-061** 宏卫生层（syntax object 卫生 + `defsyntax` 保留字）；**ADR-062** 一等未初始化绑定——作用域内前向引用报 `uninitialized-binding`，顶层前向引用报 `symbol-not-found`；**ADR-065** 续体跨宿主 barrier（四关卡，错误形态 `{:type :continuation-barrier :boundary …}`）；**ADR-067** future-call 走调度器 fiber（deref park / 自 deref 类型化死锁 / 无调度器宿主降级）；**ADR-068** 类重定义改为 `update-class` 事务化提交 + 实例惰性迁移；**ADR-069** 独立 Set 值类型；**ADR-072** 严格 Lisp-2 头位分层；**ADR-079** wind/unwind 义务矩阵 + dispatch-marker 修复；**ADR-080** docstring 注释归附制（`(documentation x)` / `(set-documentation x doc)` / `--strip-doc`）；**ADR-086** letfn 绑函数命名空间（展开改 `labels`）。
- **ADR-081 AMOP 开放点边界**（Wave C 第一项）：`defmethod` 目标解析两形态类型化——名字不存在报 `symbol-not-found`，绑定到非泛型函数报 `type-error` 并给出 `defgeneric` 指引；扩展是追加式、方法集全局共享、在途调用按进入时快照、歧义类型化拒绝保留、内建 GF 扩展点默认关闭。
- **可观察差异（迁移提示）**：①**头位只查函数槽**——值槽里的函数、续体、泛型函数一律改用 `funcall`；②**类重定义不再就地改写**——槽结构增删或改类型须用 `update-class` 并给迁移函数 `(fn (old) new-value)`，缺迁移函数即拒绝并回滚；③**模块内不得裸头位调用模块本地值槽里的泛型函数**（用 `funcall`）。
- 新合同 11 组（syntax_object_hygiene 13 / uninitialized_binding 14 / continuation_barrier 14 + js 3 + py 2 + wasm 4 / future 13 / update_class 10 / collections_set 15 / lisp2_strict_head 19 / docstring 14 / amop 6），全部三面跑。
- 迭代期整包回归 **70 套件 / 979 测试 / 0 失败**（跳过 self-hosting 四条全量门用例）。
- **合并前全量门绿**：`cargo test --locked --workspace --all-features --exclude zio-lang` → **121 套件 / 1472 测试 / 0 失败**（含 self-hosting 四条：编译器自举固定点、编译面编译程序、编译面与解释面行为一致、畸形可移植编译器输入被拒）；`cargo test --locked -p zio-lang` → **13 通过 / 0 失败**。
- 门径修正：首轮全量门在 `zio-cli` 示例合同上抓出 `examples/basics.zio` 仍用 `(get <set> k)`（ADR-069 之后 Set 无关联值，`get` 是类型化错误）——**迭代期回归只跑 `zio-core` 是不够的**，`langs/cli`／`contribs/*`／`tools/zio`／`examples/` 都在 core 之外。

## 0.7.3 — 未发布（已并入 0.7.4，无独立发行）

- 落地裁决批次一（提交 975e5fd，2026-11-28）：**ADR-070** 非有限浮点 `#f(inf)` 系 dispatch 读法严格往返（reader/打印/语法节点/meta 标量/wire-image 全链）；**ADR-071** 除零定版为正式合同（单参乘法逆 + 二元/精确除零报错）；**ADR-066** 多值传播——非尾消费封印（VM 编译器标记 + AST 消费点 + meta funcall 拦截）、尾转发三面一致、exit 显示不再泄漏；**ADR-063** unwind-protect 清理至多一次（重入放电 + 边界补执行）；**ADR-064** 终止优先合同（清理内预算耗尽单层折叠、终止直达宿主）；**ADR-073** 续体携带多值（`multiple-value-call` 重入全值投递，镜像边界保持单值）。新合同 nonfinite_float_contract（10 测）、termination_priority_contract（6 测）、multiple_values_contract 扩至 28 测、conformance 新增 6 例三面跑。实现期发现的两处预存在引擎缺口（逃逸通路 extent 钩子覆盖、restart 形状折叠收敛）按 ADR-074 决定 3 登记 00 章另行走账。
- 对齐 Rust workspace、npm 包与站点的构建身份。
- 架构复位的实施顺序与验收记录见[当前计划](docs/plan/architecture-reset.md)。
- 修 FIX-CONC-1：`(deref (future-call (fn [] 42)))` 不再吞成 nil——future-call 经统一调用入口分派（编译函数上 VM），thunk 求值错误作为本次调用的错误抛出（R-CONC-02 升级为必须级）。
- 修 FIX-MOD-1：文件模块的 `(module :name :export […] …)` 包裹形态与内联一致——装载器复用文件自身注册的模块，不再被空导出合成模块覆盖（R-MOD-03 升级为两形态必须级）。
- 修 VERIFY-LIB-2：stdlib（core.zio）内部引发的错误 span 穿出到用户调用位，不再指向 stdlib 内部行（两面过滤，错误 span 归属升级为必须级）。
- 修 VERIFY-ZOS-1：`class-slots` 等四处内建 docstring 改用 `defclass` 绑定的类名，不再教不存在的 `find-class` 入口。
- 三面统一 conformance runner 落地：58 例 × 3 后端逐例跑，VM 权威面零例外，AST/meta 分歧走台账双向强制（R-CONF-03）；meta 面补齐 `apply` 尾集合展开、`sort` 一参默认 `<`、`map` 多集合 zip-shortest。
- 13 章 FFI 用例补齐：宿主面 `ffi_contract.rs`（rs/ 别名同一性、policy 臂展、跨界拒绝形态）与嵌入面 `ffi_embed_contract.rs`（三入口）。
- 裁决批次落地（2026-11-28）：12 条待裁决 + 3 项数值小项全部收编为 ADR-061..076——宏卫生层（ADR-061）、一等未初始化绑定（ADR-062）、dynamic-wind/unwind-protect 双机制（ADR-063）、预算终止优先（ADR-064）、续体跨宿主 barrier（ADR-065）、多值尾转发（ADR-066）、future-call 并发语义 + 宿主降级（ADR-067）、类重定义事务化 + 惰性迁移（ADR-068）、独立 Set 值类型与集合操作类型保持 + sort 同质全序（ADR-069，收编 ADR-058 L05 与 FIX-LIB-1）、非有限浮点 `#f(inf)` 系读法（ADR-070）、除零定版为乘法逆（ADR-071）、严格 Lisp-2（ADR-072，收编 ADR-059 L01）、续体携带多值（ADR-073，L03）、v0.8 冻结范围（ADR-074）、registry 只读第一版（ADR-075）、ESP32 双轨（ADR-076）。已裁决未落地条款按 ADR-074 标「已裁决·落地中」，现行合同继续有效直至实现落地。

## 0.7.1 — 2026-11-25

星图首轮：星图壳成为全站唯一的页面壳。组织模型与落地口径见
[官网星图设计](docs/design/site-star-map.org)，进展记录见
[下一版本重构计划](docs/plan/history/next-release-zioge-live-site.md)。

### 组织模型

- 全站是一张图：六个一级星球（语言介绍／手册／构想／函数地图／库与 API／工具与积木）是入口，星球下的页面是节点。包含、前置、相关、对照四类关系写在内容头部（`#+MODULE`／`#+PREREQUISITE`／`#+RELATED`／`#+CONTRAST`／`#+FUNCTIONS`），构建期汇总为 `data/star-graph.json`（schema 2：112 节点／184 边）。顶栏导览、左栏结构树、右栏关系、搜索与页面本身同源，页面不各自维护导航。
- 星图壳是唯一的页面壳：顶栏（六个星球 + 全站搜索）、左栏（缩略星图、星球列表、当前星球的结构树）、中栏（正文）、右栏（本页目录 + 有名称的关系）；右栏没有内容的页面（如星球落点页）收成两栏。落点页把入口列在正文里，右栏不重复一份。
- 手册星球由分册组成：`syntax`、`tutorial` 由单页拆成章节目录（`/syntax/<章>/`、`/tutorial/<章>/`），章片页按同级次序提供上一页与下一页。

### 搜索

- 两级搜索：顶栏输入即出即时结果，回车落到 `/search` 完整结果页；结果带种类（页面、概念、实验、模块、工具、函数、宏、native、特殊形式）与所在位置。索引是构建期产物 `data/search-index.json`（442 条）。浮层里的链接不进 Tab 焦点序：上下键选择、回车打开、Esc 收起。禁用 JS 时搜索框是原生表单，结果页仍可用。

### 窄屏与降级

- 窄屏顶栏保持单行，星球导航收进菜单抽屉；左栏与右栏分别是「总览」「关联」抽屉，盖在顶栏之上，一次只开一个；抽屉打开后焦点进入抽屉，Esc 或关闭键关上后焦点回到它的开合按钮，关着的抽屉不进键盘焦点次序。
- 星图画布只做增强：没有脚本时首页星空舞台与左栏缩略星图整块不占位，首页的六个星球卡片就是完整入口；减少动态效果时只做一次静态绘制，过渡时长归零。

### 顺带修掉的既有缺陷

- 章节页与 126 个函数页 404；窄屏导航抽屉被自己的遮罩盖住；函数地图列表空白；窄屏顶栏贴边；首页死链；页面标题仍写 zioge；节点摘要带正文标题起头；非默认面正文、实验会话页与错误页贴视口左缘；常驻 REPL 按钮掉进文档流；首页没有 h1。

## 0.7.0 — 2026-11-22（破坏性 minor）

CL 语义全案（ADR-053，2026-11-22 裁决五项一起做）。语义变化以 docs/book（language-reference 数值合同、syntax-reference 点对段、sicp-guide 陷阱节重写）为准，本节记录可观察差异。

### 点对真表示（破坏性）

- `(cons 1 2)` 是 `(1 . 2)`——cons 的第二参可以是任意对象；旧「expected list」类型化拒绝退役。`(a . b)` 是数据：quote 下构造 improper list，表单位置类型化拒绝；打印 `(a b . c)`。`(a . nil)` ≡ `(a)`、`(a . (b . c))` ≡ `(a b . c)`（规范化唯一表示）。
- **空表与 nil 统一（CL 语义）**：`(list)` 是 `nil`，`(list? nil)` 为 `true`，map/filter 空结果是 `nil`——旧「空表是独立列表值」的 Scheme 式行为退役。
- `cdr '(1 . 2)` 是 `2`（tail 本身）；`length` 对点对类型化拒绝；`append` 末参任意对象（`(append '(1 2) 3)` → `(1 2 . 3)`）；`member` 返回首匹配起的尾子表（CL 语义，旧布尔语义无此函数）；`list*` 构造点对；`apply` 的点对实参列表展平。
- 新谓词/别名原生：`eq`/`eql`（同型数值相等）/`equal`（=equal?）/`equalp`（跨型数值 + 大小写不敏感字符串）。

### 数值塔：有理数与复数（破坏性）

- `(/ 3 2)` 是 `3/2`（精确有理数）——旧整数截断除法退役；除尽仍回落整数（`(/ 6 2)` 是 `3`）；`(/ i64::MIN -1)` 现在是精确的任意精度整数（旧溢出错误退役）。
- 有理数字面量 `1/2`（约简、分母正、整数吸收：`4/2` 是 `2`）；`1/0` 类型化拒绝。精确层（整数/任意精度/有理数）互相运算保持精确。
- `#C(1 2)` 复数字面量（real/imag 同类：任一部分浮点 → 双方浮点化；恰为整数 0 的 imag 剥离为实数）；打印小写 `#c(a b)`。
- `(sqrt -1)` 是 `#c(0 1)`——旧「requires a non-negative number」退役；`(abs #c(3 4))` 是 `5`（精确完全平方），否则浮点。
- `=` 跨型数值相等（CL 语义）：`(= 1/2 0.5)` 是 `true`（浮点按精确二进制展开），`(= 1 1.0)` 也是 `true`——**整数与浮点的数值相等翻转**；类别之别交给 `eqv?`／`eql`（`(eqv? 1 1.0)` 仍为 `false`）。`<`/`max`/`min` 限 real，复数类型化拒绝。
- **`mod` 翻转为 floor 语义**（`(mod -7 3)` 是 `2`，旧为截断 `-1`）；新增 `rem`（截断余数，`(rem -7 3)` 是 `-1`，旧 `mod` 行为名下延续）；两者扩展到全 real。新增 `floor`/`ceiling`/`truncate`/`round`（半到偶）单值原生。

### REPL 历史变量（ADR-053）

- CLI REPL 与站点 REPL 停靠栏携带 `*1`/`*2`/`*3`（仅成功求值移位）与 `*e`（最近错误消息）；槽初值 `nil`。Lisp-1 命名空间里 CL 的 `*`/`+`/`/` 拼写是算术原生，采用 Clojure 先例拼写（偏离 CL 记录在 ADR-053）。文档代码块与程序执行不携带历史。

### 其他

- 新原生别名：`1+`、`mapcar`（=map）、`string-upcase`（=str-upper）、`truncate`、`rational?`/`complex?`。
- 站点随精确除法迁移了整数商依赖点：OIDC 的 base64url/十六进制位分解、发行快照的体积行、会话 cookie 的 Max-Age（显式 floor 除法，令牌编码与 Node 的 `Buffer.toString('base64url')` 逐字节相等）。
- wasm 引擎随本版重建（含全部塔级与点对）；站点 REPL 停靠栏经 `eval_repl_capture` 走历史通道。

## 0.6.4 — 2026-11-22

S2 容器与 compose 切换：生产部署从 Astro/nginx 静态管线切到 zio 运行时——新 `Dockerfile.zio-site` 四阶段（runtime 构建 → dist-zio 内容/资产构建 → apps/server + dist-zio 打包 app-kind zioge → 运行时服容器），`tools/build-site-zioge.sh` 升级为全量站点打包（154 个资源随容器资源区分发：内容 JSON/`_assets`/wasm/favicon/brand，statics--serve 资源区优先），`docker-compose.dokploy.yml` 切换 dockerfile。打包容器无 checkout、无 web-root 启动（§11.4-1），本机 .zioge 探针：星空首页/概念页（三栏星图壳）/实验页/静态资产/wasm/404 全对，页脚构建戳真实。

## 0.6.3 — 2026-11-22

星图切片一（site-star-map.org §星图首轮实现与验收）：官网首页升为 2D 星空——六个一级星球（语言介绍/手册/函数地图/构想/交互空间/应用）canvas 星空 + 语义卡片兜底；打开节点进入三栏聚焦（左总览 dock / 中央正文 / 右「关联」邻接：所属星球、子节点、前置、相关、对照）。star-graph.json 内容图（88 节点/89 边）与 SSR 邻接、客户端 canvas 同源；概念/概念列表/实验页穿星图壳（v1/zh）；旧首页等价去向 /welcome/；窄屏中央优先 + 关联/总览抽屉；禁 JS 语义列表完整可达。修复：doc-worker URL 构建期不改写（运行期 404）、engine 在 Worker 语境的 base 解析、canvas 在 CSS 生效前的布局错位、入口脚本 commit 击穿戳。

## 0.6.2 — 2026-11-22

界面完整重写第一片（zioge SSR）：全站页面族迁入 apps/server 纯 Zio 服务端渲染——13 个页面族（首页、文档六族、语言地图、参考、工具、路线图、Agent、下载、playground、积木工坊）由 site-content.json 内容图驱动直出，与旧 Astro 输出逐项对拍同形；客户端资产改 Bun.build 七入口分包管线（site/repl/agent/blocks/function-map/map-view/doc-worker）；旧 concepts 路由 302 迁移到版本化路由；concepts-graph.json 快照随源码刷新并修复 tutorial 死链。

## 0.6.1 — 2026-11-22

从本版起执行**合并纪律**：每个并入 main 的 PR 至少把 workspace patch 版本号加一（AGENTS.md「版本与合并纪律」）；站点/镜像构建必须携带真实 git 构建信息，`dev` 占位只允许出现在拿不到事实的场合。本节同时并入此前滞留「未发布」的 issue 批次（#31–#37）与各战役切片（它们已随 main 部署上线）。

### 构建产物身份（ADR-049）

- **部署镜像携带真实 git 字段**：此前 Dokploy 云端构建 compose 不传 `ZIO_BUILD_*` args、`.dockerignore` 排除 `.git`、`oven/bun:1` 无 git——三路全空，页脚显示「Git 构建信息不可用」。修复：`.git` 随构建上下文进入站点镜像构建（22MB，不进最终镜像），builder 阶段安装 git 并 `git reset --hard HEAD` 把 partial COPY 的工作树恢复成与 HEAD 一致（否则 `git status` 把未 COPY 的路径全报成 deleted，伪造 dirty=true）；空串注入不再算注入（compose 未传 args 时 `ENV ZIO_BUILD_COMMIT=` 是空串，旧逻辑用 `??` 判空会遮蔽 git 回退——线上降级根因之一）；detached HEAD（部署 checkout 到最新提交）经 `git name-rev` 解析回上游分支名（只认 HEAD 恰好等于远端分支尖端的答案，`~n` 形式不折算）；构建写出的文件（npm 身份文件、站点构建期刷新的 release-latest.json）不算工作树脏。合同：build-info 单测 +3（空串注入不遮蔽 / detached 上游分支解析 / 构建写出文件不算脏）。

### 执行基座

- **会话级虚拟文件基座**（#31，PR #50）：harness Session 的 `BufferIoHost` 文件表按 session 建而非按 run 建——MCP 多 run 工作流（run 1 `spit`、后续 run `slurp`）不再丢失；跨 session 依旧互相不可见；能力门（FileRead/FileWrite）每 run 照旧包裹不回退；输出捕获与 stdin 仍严格 per-run（每 run fork 全新缓冲，只共享文件表）。仍是纯内存虚拟 FS，canonicalize 虚拟路径语义不变。MCP `create_session` 文档与工具描述同步；合同测试 +3（跨 run 持久 / 跨 session 隔离 / 授权门不回退）。

### 传输层

- **受控进程传输抽 `zio-proc` 小 crate**（#37，PR #51）：spawn 纪律（setpgid 进程组 + rlimits + env_clear + 关继承 fd）、NDJSON 帧有界读写（deadline）、stderr monitor 封顶、组杀/收尸单源化到 `contribs/native/proc`（依赖恰好 libc + serde_json，无 tokio/rusqlite/ureq）；zio-host `transport/process.rs` 839→558 行（-33%）、zio-py `sidecar.rs` 530→220 行（-58%），两侧只剩授权检查与错误文案映射（结构化 `ProcError` 枚举保错误前缀逐字不变）。纪律差异以 config 字段承载（RLIMIT_AS/CPU/NPROC/关 fd/stdout 累计封顶），py 侧随共享变强（空闲期 stderr 也封顶、lifetime 空闲也杀）。新 crate 15 单测，host/py 现有测试全绿。

### wasm 与站点

- **wasm bundle 命名统一**（#33，PR #47）：公开产物 `zio_core_bg.wasm` → `zio_core.wasm`（含 `zio_core.wasm.d.ts`；glue 兜底 URL 同步补丁，二进制 import 命名空间 key `./zio_core_bg.js` 属 wasm-bindgen 内部契约保留）。**Breaking**：直接断旧名，不留兼容（消费者基本只有站点；npm @lszio/zio-core 0.6.0 files 字段随新名）。tools/build-wasm.sh、站点 engine.ts、npm 包、CI/release 工作流、bundle 合同同步。
- **A01 真浏览器 DOM 验收完成**（#34，PR #47；挂账自 2026-10-12）：真 Chromium 逐面驱动五站点面全过——REPL 挂载+交互执行（49/42）、函数页 DocExecution 运行（`=> "1-:x"`）、agent 场景 eval_capture 输出面板、语言地图 canvas 点击（`#node=l7-query` 深链 + 详情面板）、积木工坊拼装+运行输出（`你好, 世界` / `[0 2 4 6 8]`）；feature-matrix A01 行升 Accepted。记录见 docs/plan/history/2026-11-16-a01-real-browser-acceptance.md。

### 发布面

- **zio-lang（pyo3）PyPI 发布面备好**（#36，PR #49）：wheel 策略定稿 **abi3-py39**（每平台一个 cp39-abi3 wheel；maturin 1.16 实测一次通过，wheel 装机冒烟 eval/Session/eval_capture/ZioError 全过）；pyproject 元数据补齐 + version 动态取自 workspace；release.yml 新 `python` job（四平台矩阵，与 native 同 runner 集合，wheel 失败阻塞 release）并纳入 release-info.json。GitHub Actions 停用期间走手动路径（tag 后 maturin build → `gh release upload`），步骤见 docs/plan/release.md「Python wheels」；PyPI 包名 zio-lang 查证可用（2026-11-16 404），上传等账号/token。

### 设计

- **ZIO-030 统一嵌入合同设计草稿**（#32，PR #48；docs/design/embed-contract.org）：js/ 双家族统一合同——arity 分派 + `(js/new {:global? true})` 全局会话形态，wasm 族成为 native 族特例，单参/双参用法双零迁移；实现待后续战役。
- **rs/ 声明式 cargo 依赖设计草稿**（#35，PR #48；docs/design/rust-deps.org）：`:rust-deps` 清单 + 桥 crate 生成（挂进既有 `zio build` 流程）+ 锁文件/离线对齐 WP-08；先决 WP-09 值合同，实现待独立战役。
- **zioge 0.7 战役 P0 合同冻结**（feat/zioge-live-exploration）：ADR-045～048（单一 ZIP 容器 `.zioge` + 受限 Zio data 清单 + 显式旧格式转换；统一 I/O 四模型与外部环境契约；`;; doc:` 前缀退役 + 默认 Org + DOC_FORMAT 头 + 单一文档模型；统一探索协议 + MCP stdio/Streamable HTTP + llms.txt + Agent 权限不继承）；新设计文档 docs/design/{zioge,exploration}.org；计划文档 §2 勘误、§10.4 性能预算登记、§14 冻结表；P0 冻结记录 docs/plan/history/2026-11-16-zioge-p0-freeze.md。实现自 P1 起，本文不宣称能力交付。
- **ADR-047 文档统一落地（P5-s1）**：`;; doc:` 前缀全仓退役 631→0（迁移前后 326 符号 doc 文本逐字节一致）；DOC_FORMAT 头（org/markdown、块级覆盖、未知值类型化报错）+ describe `:doc-format` 字段；**行为变化：`doc:` 不再 force-include 注释块**——文件头位置的注释块不再因前缀变成定义文档（仓库源码经核对无依赖，测试 fixture 已随迁移）；站点提取器对齐（defun 入面——std-core 参考页 15→78 符号）、教学页新约定、symbols.json 运行时导出重建；self-build --verify 固定点绿。markdown 仅声明/剥离/透传层，正文语义属 DocRecord 模型未宣称完整。提取语义单一权威（s2）挂账：运行时模块面仅覆盖 2/10 libs 文件，需先补模块入口面。

### zioge 战役（0.7，进行中）

- **P1 zioge 容器与快照缺口**（aea318c）：`langs/core/src/archive.rs` 确定性 ZIP 容器（stored+deflate、固定时间戳、NFC/大小写/保留名/盘符路径规则、逐条目预算 512MB/压缩比 100×、symlink 与未知压缩方法 fail-closed）；`image/zioge.rs` manifest 受限 Zio data 解析（不 eval）+ 确定性发射（emit→parse 固定点）+ kind env/app 一致性 + open 五层校验（预算→清单→逐条目 sha256→图结构→runtime major.minor 兼容）；快照缺口闭合：fn_index 编址（无名编译函数可恢复）+ 编译宏恢复（旧实现必报 malformed reference 的实证缺陷）；合同 `archive_contract` 13 + `zioge_contract` 11。全量门（exclude zio-lang 口径）73 套件/903 全绿。
- **P2 资源文件系统**（3f215fb）：BufferIoHost 字节化 + 字节/资源 trait 方法与类型化 `ReadOnlyPath`/`QuotaExceeded`/`EncodingError`；`vfs.rs` 组合层（MirrorMount 只读挂载 + VfsHost 路由 + ExternalMount + `Session::with_mounts/with_workspace`）；新 native `slurp-bytes`/`spit-bytes`/`resource-slurp`/`resource-list`（147→151）；`ModuleRoots` 拒绝非 NFC 模块名；zio-host `external_mounts` 授权目录适配（P2-b）+ `mount_contract`。合同：资源读取不需 FileRead、无宿主回退、require 不从镜像加载代码、段边界挂载匹配。status 948 tests / 151 natives。
- **P3 外部契约与提供者**（42e8b3b）：manifest `:external` 类型化（archive/env/secret/public-key/database 五 kind 受限字段表，fail-closed，未知 kind/字段/缺 id 类型化拒绝）；`bindings.rs` 部署绑定文件（受限 Zio data、不含敏感值、provider 值域冻结）；宿主提供者——env 白名单注入、archive 摘要校验+安全解包挂载、secret/public-key 不透明句柄（进镜像保存带对象路径拒绝、Display/Debug 只出安全标识、明文宿主显式提取）、SQLite（READ_ONLY 三类状态检查）/PostgreSQL（BEGIN READ ONLY、凭据脱敏，错误只含 host:port/db）；**tar.gz 安全解包收敛 core 共享防线**（`archive_tar.rs`——`zio pkg` 与 archive provider 同一规则，恶意归档拒绝更严）；合同 external_contract 12 + provider_contract 25（含同一镜像两套绑定端到端）。**挂账**：PostgreSQL 真实例集成待网络环境（docker blob CDN 不可达，夹具有界跳过未伪造）。
- **P4 生命周期与 CLI 切换**（9e0546d）：`zio image check/prepare/run --bindings ENV` 全链——check 三态清单（ready/skipped/failed）+只读+零残留+凭据脱敏；prepare 操作计划先行+幂等+破坏性需 `--authorize-destructive`（文件字节不变拒绝）+P3 checker 自验证；run 前置验证 fail-closed 不准备+**恢复钩子**（`:hooks` 类型化形状、depends 支配 order、每钩子 1M 步预算、失败=就绪失败+逆序清理）+env 白名单注入+归档挂载；失败清理无半就绪（真实 SQLite 文件钉住）。产物切换：save 默认 `.zioge`、`zio build` 接受 `.zioge` 载荷（ZIOBNDL1 footer 机制不变）、harness/MCP PK 分派、**legacy run/inspect 拒绝并指路 convert**（旧名只留历史与转换边界）；smoke 全链迁移 + legacy 边界段。合同 image_lifecycle_contract 18（真实 CLI 子进程）；端到端 17 步链路实跑（含抓修 prepare 半成品库真缺陷）。**挂账**：钩子墙钟 timeout（步数预算已交付）、prepare 种子仅 SQLite、CLI save 无 --kind/--entry/--hooks 旗标（API 装配面已支持）。
- **P6-a 内容图谱**（8351f5e）：站点概念数据模型（`#+ID/VERSION/LANG/REVISION/RELATIONS/EXPERIMENTS` 头关键字 + `version-maps.org` 显式版本映射，路径 `<version>/<lang>/<id>.org`）+ `build-concepts-graph.mjs` fail-closed 校验生成器（ID 唯一＝文件名、翻译 RELATIONS 一致、悬空目标、contains/prerequisite 无环、唯一 prerequisite 根+首路径连通、实验双向回指；注入悬空/环/重复 ID 全 exit 1）接入 build 管道；首条核心路径七概念 zh/en 双语 v1+v2 演化（v2＝回退解析文件级继承）+ 三类核心实验声明；`public/data/concepts-graph.json` 为 tracked 生成数据（重跑字节级确定）。示例经 CLI 实跑 48/48。**边界**：实验仅内容+形状校验（执行归 P6-b）；概念页暂由 catch-all 路由承载，专用探索 UI 归 P8。
- **P6-b 实验运行协议**（d1be16e）：`ExperimentSession`（种子源码/zioge 镜像初始环境互斥、步骤共享持久上下文、会话隔离、重置共用装配路径重建、关闭类型化拒绝、观察带修订标记+双截断标记；失败步骤不推进修订、副作用不回滚——重置是唯一恢复手段）+ **受限 runner**（一次会话一个 `zio-experiment-runner` 子进程：setpgid 进程组+rlimits CPU/NPROC/NOFILE/CORE+env_clear 零白名单+NDJSON 帧帽+lifetime monitor 组杀；ExitClass 八类结构化+SessionDead；取消=线程安全组 SIGKILL 阻塞中可达）+ MCP experiment 七工具（执行全部经受限子进程，不继承 SSR/生产绑定）。三类核心实验真实可执行合同（闭包共享/隔离、宏重定义生效、能力拒绝不回退宿主 FS）；故障注入 5/5：无 cooperative 预算死循环由 lifetime 组杀兜底（进程防线独立于 fuel）、RLIMIT_CPU SIGXCPU、组杀取消、8MB 输出帽、协议违约结构化；环境零共享 `/usr/bin/env` 机制级证明。合同 experiment 21 + runner 17 + mcp 15。**挂账**：MCP `seed_image` 客户端路径白名单（P7A 远程前闭合）、RLIMIT_AS/OOM 注入仅 Linux 合同（macOS 由 CPU rlimit+lifetime 兜底）、远程传输归 P7A。
- **P7-a 交付闭环（§11.4）**：`zio image save` 新 `--kind app --entry --resource` 旗标（app 清单 + 容器应用资源区）；launcher `--app PATH.zioge` 无 checkout 启动（开箱全校验 → restore → 新 host 面 `host/resource-read/bytes/names` 容器资源读取 → 清单 entry 按 ADR-044 头序收 `[argv config]`）；SSR 内容链镜像资源源首位、静态资源容器优先；打包脚本 tools/build-site-zioge.sh。无 JS 表单面：实验页创建表单 + 会话页运行/观察/重置/关闭（urlencoded，字段域受限 ASCII），与 `/api/experiments` 共用同一 runner 冻结合同。**验收**（history/2026-11-19-p7a-delivery-acceptance.md）：/tmp 仅镜像+二进制+空 app-root 启动实证（内容与样式全部来自镜像）；真 Chrome 禁 JS（scriptEnabled=false 双重）闭包实验 7/7、原生多值实验 8/8 全流程 PASS（多值 302/0-1-3/:end-nil/105 全为真实 runner 交付）；类型化诊断三例（缺镜像/版本不符/kind 错误）；HTTP 自检 21 PASS 回归。**多值实验内容**：experiments/{zh,en}/multiple-values-returning.org（不加载 std.cl），values-and-expressions 双语回指，concepts-graph 重建（4 实验）。
- **P7-b 匿名会话与用户状态（§11.3）**：apps/server/sessions.zio——会话 id = SHA-256(32 字节随机 ‖ 时钟) 十六进制；Cookie `p7a_sid`（HttpOnly/SameSite=Lax/Secure/Path=/，Max-Age=空闲 TTL 7 天）；get-or-create（命中续期/未命中或过期重建）+ TTL 清扫（服务端删除入口）；进度记录（概念阅读 + 实验执行，经 pump `:anon-next` 回写）；合并语义纯函数 `sessions--merge-progress`（P7-c 登录接线点：概念最近时间戳、实验运行累加、步号/时间取较新——本片离线探针 8/8 验证，不接登录）；所有权按调用者既有 Cookie 判定（`sessions--owns?`），两个创建点绑 owner（无 Cookie API 客户端 owner=nil 保持兼容），路由层 `experiments--guarded` 包 9 个会话操作点，跨所有者 → 403 ownership-denied 类型化。新 GET `/session` 进度页（只渲染本人记录，sid 脱敏前 8 位）；selfcheck 扩至 **27 PASS / 0 SKIP / 0 FAIL**（19–24 会话面：发放/连续性/进度记录/双用户隔离矩阵/未知 sid 重发/sid 不落日志）；curl 场景电池 14/14（app 镜像无 checkout 实跑）。**边界**：合并不接线（P7-c）；7 天 TTL 不实跑（重建分支经未知 sid 同分支实证）；无 Cookie 客户端会话即抛（API 兼容设计）。验收（history/2026-11-19-p7b-sessions-acceptance.md）。
- **P7-d 缓存与多镜像选择（§11.3/§8.3）**：apps/server/cache.zio 公共 SSR 渲染缓存——键 =（内容摘要, 版本, 语言, 路由, 渲染器修订）分区，FIFO 上限 64，个性化页由构造不进缓存。content.zio 受信挂载注册表：主源别名 main（摘要 = 图字节 SHA-256）；附加挂载宿主经 `<app-root>/images/mounts.json` 声明（别名/相对路径受限，任一条目不可加载 → 启动期 fail-closed 退出）；激活挂载经 `<app-root>/images/ACTIVE` 指名（每请求解析，未知别名保持当前——坏 ACTIVE 不拒服务），切换落 NDJSON `p7d-mount-active`。实验会话钉定创建时挂载的条目与摘要（API/表单两创建点；运行素材只从钉定条目取——切换不静默升级旧会话），创建/运行应答与会话页带 `content-digest`。公共页 `x-zio-content-digest` + `public, max-age=60`；摘要 URL `data/concepts-graph.<前缀>.json` 命中 → `immutable` 长缓存、不匹配 → 404 不回退；个性化页/错误页 `no-store`；通用静态 `no-cache`。selfcheck 扩至 **33 PASS / 0 SKIP / 0 FAIL**（25–30：摘要头/跨版本分区/镜像切换+钉定+显式新环境/坏 ACTIVE/切回分区共存/摘要 URL）；镜像模式 curl 电池 **9/9**（无 checkout 启动 + ACTIVE 切换全链）。**边界**：挂载集=SSR 内容层（容器级 runtime/wasm 切换归部署片 §13）；实验会话无 TTL（"到期"挂账）；切换全局（两镜像并发经钉定会话+激活达成）。方言实证：`recur` 不进 try 体（两处改为先捕获成值）；form-run 单臂 if 结构隐患顺手修复。验收（history/2026-11-20-p7d-cache-mounts-acceptance.md）。
- **P7-c OIDC 身份——provider 无关实现（§11.3；真实 provider 闭环挂账，不记完成）**：apps/server/oidc.zio——部署绑定 `ZIO_OIDC_*` 经 `--app-env` 白名单 + `host/getenv` 注入（缺配置 → 503 oidc-unconfigured 不影响启动）；discovery（host/http-request no-redirect，issuer 严格比对，缓存 1h，不可达 → 503 oidc-unavailable）；Authorization Code + PKCE S256（verifier 只存服务端 pending 表，challenge=base64url(sha256(verifier)) 纯 zio 无填充实现；state 一次性 10 分钟 TTL）；callback：state 一次性（error 分支亦消费——重放 400 oidc-state-invalid）、provider 拒绝 401 oidc-denied、交换/userinfo 失败 502 oidc-failed（消息不含令牌/密钥）；登录成功**会话轮换**（新 sid + Set-Cookie）+ **匿名进度并入**（sessions--merge-progress 接线到真实登录流）；登出销毁身份/进度 + 清 Cookie + end_session 303（不用 id_token_hint——令牌不落 URL/日志）。**CSRF/Origin**：全部写方法 Origin 与 Host 同源校验，跨源 403 csrf-rejected。**设计取舍（如实）**：身份经 provider userinfo 端点建立（TLS 直连 + PKCE + client_secret 绑定），本地 JWS 签名验证未做（host 面无 crypto native）。selfcheck 扩至 **41 PASS / 0 SKIP / 0 FAIL**（31–36 OIDC 面 + 37–38 **Basic Auth 过渡登录面**：部署方要求真实 provider 前先有可用登录——`ZIO_AUTH_BASIC_USERS` env 白名单注入，401 挑战/浏览器原生对话框（无 JS 合同友好）/与 OIDC 同一 establish 公共路径（轮换+进度并入）/登出换 realm 冲缓存凭据；realm 仅 ASCII 实测教训；纯 zio 标准 base64 解码两处自建缺陷实测抓修）。本进程 stub 仅验证机制**不冒充真实 provider**——登录→回调→令牌校验→登出真实闭环与拒绝场景为关账项（待真实可达 provider 实测后补记，计划 §14.2）。验收（history/2026-11-20-p7c-oidc-readiness.md）。
- **语言语义 L2：Multiple Values 返回协议**（ADR-050，2026-11-19）：`values`／`multiple-value-bind`／`multiple-value-list`／`nth-value`／`multiple-value-call` 成为核心特殊形式（三面一致，不加载 std.cl）——默认每函数恰一值；`(values x)` ≡ x（单值快捷零寄存器写）；单值上下文取主值、零值主值 nil；mv-bind 缺值补 nil 多余丢弃；`values` 不是一等函数值（`(funcall #'values …)` 类型化拒绝）。**ABI＝双通道**：VM/AST 面 thread-local 寄存器（调用入口无条件清除＝过期边界）；meta 面求值器状态通道（`:mv-pending`/`:mv-keep` 一跳宽限）——与 VM 清除机制解耦（实测教训：统一 thread-local 在 meta 面不可行，宿主调用包装打地鼠式豁免不可持续）；**seal 纪律**：编译器在每个非多值消费点（实参位/do 中间形/let init/def/set/and-or 中间步）values 交付后发射 `[:mv-seal]`——`(do (values 1 2) 99)` 作为 mv 值形式 CL 语义正确（bind 见 99 单值）。wire 七新指令四面同步；尾调用/条件分支/handle body 保值；续体 resume 不保值（类型化合同钉板：同一 bind 首次执行见多值、resume 重入见单值）；funcall/apply 保值钉在 AST/VM 面（meta 面直调保值、宿主中转调用不保值——文档化分歧）。顶层出口显示来自真实返回协议（寄存器 >1 值渲染 `1; 2; 3`，bundle 与 CLI 共用 exit_display）。新合同 multiple_values_contract（20×3 面 + vm-only 3 测试）。文档：syntax-reference/language-reference 新行 + 保留名清单 + apropos 五条目。
- **语言语义 L1：CL 原生语义实现与收口**（feat/lang-semantics；ADR-044 L1 增补注，2026-11-19）：flet/labels 成为核心原生特殊形式（三面一致——flet 隔离＝CL 语义，labels 自/互/前向递归，参数与 defun 同一三态判别含 &optional/&rest/&key），std.cl 的同名展开宏退役（export 8→6，加载 std.cl 不再遮蔽原生形式）；`lambda` 为 fn 的 CL 风格永久别名（三态参数同 fn，`#'(lambda …)`/`(function (lambda …))` 可用）；参数诊断四类三面同串——too-many-args（修复守卫发射漏 quote 的既存缺陷：条件名被求值致所有面报 symbol not found，旧合同断言假绿掩盖、B3.4 VM 面挂账同源闭合）、missing-required-arg（欠实参，新增类型化错误，meta 面同步）、invalid-keyword-arg（未声明 &key 键由静默 nil 改为类型化条件，language-reference 先行宣称的实现补齐）、no-matching-arity（已有）；编译面特殊形式不被宏遮蔽（CL 保留字规则，三面一律特殊形式优先）。实测修复四处编译面既存缺陷：flet/labels body 无条件尾位置（实参位调用时替换调用者帧、print 从未执行）、`[:store]` 泄漏破坏同帧后续调用的 callee 选取、zc-ll-split 缺 state 参数（lambda-list 校验错误炸出 get-on-symbol）、meta 面 `#'…(fn/list)…` 的 :eval 帧无 resume 臂（先在不可用）。meta 面补齐原生 flet/labels/lambda 分支与 too-many 守卫（闭 B3.3 compile-face-only 缺口）；三面解析 miss 统一 WP-07 `symbol not found` 口径（meta 面 undefined function 收敛）+ meta 面值位读函数名补 FunctionHint。新合同 cl_native_contract（17×3 面，不加载 std.cl）；lambda_list_contract 重写（VM 面解锁+假绿修正）；cl_compat_contract 收缩。loom/groiz 零调用方（grep 核对）。验收记录 docs/plan/history/2026-11-19-language-semantics-l1.md。
- **文档语义清理与特殊形式引导读**（2026-11-20）：`#'defun` 不再是死胡同——特殊形式名（52 名）经 `#'`/`(function x)` 与裸值位读，三面（AST/VM/meta）改为 `SpecialFormHint` 类型化拒绝（仍 `symbol-not-found` 可捕），消息指路 `(help 'defun)`/`(doc 'defun)`；`(help 'defun)` 本身可用（kind `:special-form` + 中文 doc）。文档糟粕清理：syntax-reference 特殊形式清单 44→52 名（补 perform/handle）并修正「编译面宏遮蔽特殊形式」为三面一致（ADR-044 L1 决定 4 已交付）；adrs.org ADR-043/044 排序恢复编号序、ADR-043/044/050 补状态行、ADR-044 L1 增补注补 L2 收口注（invalid-keyword-arg/missing-required-arg/flet-labels lambda-list 等「未落地」段不再描述现状）；7 处 `../manual/` 死链改 `../book/`；DESIGN.md 架构指针改 `docs/design/*.org`；fmt.rs `#(` 注释纠正；symbols.json 重导出（52 特殊形式全齐）。站点示例 defn→defun 主面统一（intro/map/agent 场景/doc-execution 初始源/reference 占位），lexical-binding 页「defn 双槽主面」反向断言改正；app 入口 py.zio 的 defn 保留（入口走值槽）。lisp2_contract +4 测试。
- **P7-0 构建产物身份**（ADR-049；e72a494+6178a01+a84a09d）：产物自证来源——统一戳形状（`name/version/commit/ref/build_time/target/profile/dirty`）随产物同行。bundle 载荷新增**可选** `build` 字段（旧载荷照常解码运行，不是坏产物）；WASM 引擎导出 `build_info()`（浏览器侧从模块自身读身份）；npm 包随包携带 `build-info.json`；站点构建期注入同一形状并在页脚显示所加载产物的版本／分支／commit／构建时间（占位字段整行不显示）。未知值一律占位串 `dev`（与发布管线 `assert.notEqual(info.build_time,'dev')` 同一语义，不伪造 hash 或时间）；时间恒 UTC ISO-8601 `Z` 形式；来源优先级 `ZIO_BUILD_TIME` > `SOURCE_DATE_EPOCH` > commit `%ct` > 墙钟（`SOURCE_DATE_EPOCH` 固定时两次构建一致）。发布流程补 npm job 的 stamp + wasm 注入 + 身份文件入包。合同 build 8 + bundle 12 + 站点 6 + npm 10 全绿。**行为变化**：bundle 载荷带戳后本地重复构建不再字节相同（可复现构建须显式设 `SOURCE_DATE_EPOCH`）。实测抓到两处真实缺陷：git `%cI` 带提交者本地时区偏移（同一 commit 换时区即产出不同字符串）改用 `%ct` 换算；epoch 测试常数写错。

### 仓库约定

- **Issue 规范**（PR #46）：GitHub 表单四块结构（说明 / 场景 / 复现 / 关联）+ `type/*` 与 `area/*` 两级标签 + AGENTS.md 规范节；#31–#37 正文按四块回填并打标签。

## 0.6.0 — 2026-11-15

主题：**仓库与产品形态的 0.6 一轮**——组织收敛、产物自描述、站点产品化、WP-08 包管理、工具自宿。tag 与产物发布在 GitHub Actions 停用期间待手动执行（发布/部署后续参考 dokploy 路径）。

### 自宿工具（脚本即示例）

- **`tools/zio/` 工具目录**：仓库工具链用 zio 自己写——`export-symbol-map.zio`（自 tools/ 迁入）、`project-status.zio`（吸收 project-status.sh 的状态表核心：crate 数/特殊形式/可运行示例直接从文件算，cargo/rg 独占的两个事实由薄壳经 stdin 传入，stdin 为空时如实显示 "-"）、`pkg-registry.zio`（校验 registry/packs.zio 与 WP-08 合同一致：schema/source 模板/versions/universal·targets/sha256 十六进制形状，违规 (error) 带命名原因非零退出）。
- **`manifest.tsv` 同一约定**：`file|status|stdout 标记`，example_contract 扩展为双树实跑（examples/ 与 tools/zio/ 同一 runner）。
- **站点 `/tools/` 页**：tools 集合（zioLibDocs 同一 `;; doc:` 提取，指向 tools/zio/），每脚本一页：头文档 + 符号 + 可在线运行的示例块 + 仓库源码深链；导航新增"工具"。脚本即示例——工具、文档、合同测试一份源码三处受益。

### 包管理（WP-08）

- **pkg 数据文件是 zio data，不是 JSON**：项目清单 `zio.pkg`、锁文件 `zio.lock`、registry 索引 `registry/packs.zio`、pack 清单 `PACK.zio` 全部走与源码同一个 reader——零转换差异（自宿工具 `(read-syntax)` 直接吃），`;;` 注释合法（锁文件头部写明"生成物勿手改"），发射端键排序 + 72 列内联预算保证重生成零 diff；数据形状合同只收字符串/整数/布尔/向量/keyword 键 map，list/symbol/float/nil 拒绝并说明原因。Rust 侧不再依赖 serde_json。
- **`zio pkg` 命令族**：init / add / remove / update / install [--offline] [--frozen] / list / pack——项目清单 `zio.pkg`（约束仅精确与 `^` 两式）、锁文件 `zio.lock`（版本 + 归档 sha256 内容身份）、仓库内 registry/packs.zio 索引（universal 源包 + targets 二进制包）、缓存 `$ZIO_HOME/packs/<name>/<version>/`；锁文件重装字节一致、断网命中缓存、缺包/校验失败/冲突明确报错（WP-08 验收逐条，package_manager_contract.rs 9 测试在临时项目+临时 HOME+真实本地包源上跑真 CLI，夹具与解析合同均以 zio data 表达）。
- **锁文件即授权根**：`language_roots` 把锁定的 pack 缓存目录作为普通 `ModuleRoots` 传入——与 `--lib-dir` 同一机制，无新特权；损坏的锁文件让运行失败而不是悄悄丢根。安装 ≠ 授权原则不破（PACK.zio 的 capabilities 是需求声明）。
- **解包防线**：`..`/绝对路径/ symlink/顶层白名单（PACK.zio、`<name>/`、`bin/`）逐条拒绝；tar 权限位保留（二进制 pack 的可执行位不丢）；staging→rename 原子落位。
- **MCP 即 pack**：`zio mcp` 子命令从锁定的 mcp 包 exec `bin/zio-mcp`（stdio 直通，退出码透传）；缺包时提示 `zio pkg add mcp`。端到端实测：真 zio-mcp 二进制打包 → 本地 registry → `pkg add` → `zio mcp` initialize 握手返回 serverInfo。
- **zio-mcp 修复**：stdin EOF 后 drain 响应通道再退出——一次性客户端（发一条请求即关管）不再丢最后一条响应。
- 设计文档 docs/design/packages.org（术语分层/清单/锁/registry/缓存/命令/授权边界/明确不做/合同验收）；install.sh 把 registry 索引随产物分发到 share/zio/registry。

### 站点产品化

- **函数独立页**：325 个符号每符号一页 `/reference/functions/<slug>/`——签名、文档、可运行示例（共享会话）、源码位置深链、同类符号导航；slug 层（symbol-slug.mjs）解决 73 个含 `? ! * ->` 等符号名的 URL 安全问题，构建端与列表端共用同一实现。
- **语法参考升级**：`/syntax/` 页新增构建期生成的"特殊形式"章节（46 个逐一列签名与文档，由 L7 运行时导出的 symbols.json 投影，ADR-025 单一事实）。
- **入门子页**：intro.org 展开为 7 页（什么是 zio / 五分钟上手 / 语言速览 / 设计理念 / 能力与授权 / 生态与互操作 + 枢纽页）；org `file:` 相对与绝对链接正确映射为站内路由。
- **语言地图**：`/map/` 知识图谱——36 节点（8 分支：核心语义/类型数据/执行内存/能力边界/模块包/互操作/查询演化/生态交付），每节点"概念/设计思路/延伸知识"三段；Cytoscape + dagre 横向层次布局、分类着色、搜索聚光、hash 深链、右侧详情面板；`build-map-graph.mjs` 构建期校验（唯一根、悬空引用即失败）产出 map-graph.json；pages 集合同时为每节点生成静态 permalink 页；相关节点 RELATED 虚线边。
- 导航重构：入门 · 语言地图 · 语法与函数 · 下载 · 在线运行 · 积木。

### 发布自描述

- **构建 provenance 进二进制**：release 流程导出 `ZIO_BUILD_COMMIT/REF/TIME/TARGET`（`build.rs` rerun-if-env-changed 保证变更触发重编译），本地构建诚实报 `dev`；新增 `zio --version` 与 `zio version [--json]`（version_contract.rs 钉住无戳占位契约，release verify job 断言注入侧）。
- **产物 manifest.json 增强**：新增 `ref`、`build_time` 字段；`bin/zio-mcp` 随归档分发（install.sh 构建 + staging 三二进制）。
- **GitHub Release 附 release-info.json**：版本/tag/commit/build_time + 全部产物 bytes/sha256；发布后 best-effort 刷新站点下载页快照。
- **站点 `/download/` 页**：构建期 `fetch-release.mjs` 拉最新 Release（gh → token → 匿名三级回落，失败落提交快照），展示版本、校验与平台产物表 + npm/直下两种安装方式。

### 仓库组织与站点

- **内容收敛 `docs/` 单树**：`plan/` 整体迁入 `docs/plan/`（含 history/），`docs/manual/` 更名 `docs/book/`；根目录不再散落内容目录。
- **站点只渲染产品面**：`docs/`（design/book/blog）与 `plan/` 语料全部下架（含 plan/history 不再生成页面）；导航收敛为入门/函数地图/库与 API/能力路线/在线运行/积木；语料深链改为仓库 GitHub 链接。
- **`npm/` 迁入 `contribs/node/`**：`contribs/node/zio-core/`（wasm 引擎包）与 `contribs/node/zio/`（CLI 安装器）；release.yml/ci.yml 同步。
- 发行同步：Dockerfile 不再拷贝/服务原文语料；install.sh 产物文档改为 docs + examples（plan 不随产物）。
- **修复 project-status.sh**：rg 模式对齐 0.5 代码形状（`NativeFn::new(`，旧模式在 L7 重构后匹配 0 行且被 pipefail 静默杀死）+ rg 空匹配守护；`docs/plan/status.md` 重生成（9 crates / 862 tests / 46 特殊形式 / 147 natives）；feature-matrix 证据链接随布局迁移，loom/learning 分流项改指 use-zio/loom 与 use-zio/groiz 真实路径。

### 能力包（插件）

- **CapabilitySet::union / from_bits / is_empty**：多能力授予组合可表达（仍是 launcher 固定，harness 从不自授）；zio-mcp `create_session` 移除单能力限制。
- **`(language-capabilities)` schema 2**：新增 `:engines` 表，按 js/py/host 三族报告入口符号是否已在当前 root 注册——presence 是注册真值，不等于授权。
- **`buffer->string`**：UTF-8 解码 native（HTTP JSON 响应路径必需）。
- **首批能力包** `libs/plugins/`：`:libs.plugins.gh-issues`（GitHub issues REST 包装，token 经 `--app-env GITHUB_TOKEN`）与 `:libs.plugins.procs`（NDJSON 协议 worker 编排）；`(plugin-manifest)` 内省约定；require 按需装载、fail-closed 拒绝（docs/design/plugins.org）。

### FFI 前缀与反向嵌入

- **zio-py（`py/` 族）**：launcher 双授权（`--app-py-python`/`--app-py-bridge`，半授权拒绝）的真实 Python sidecar——NDJSON 帧协议、进程组隔离 + rlimits、严格 JSON profile 值映射、单例会话同线程（ADR-014）；`py/start`·`eval`·`call`·`close`。
- **rs/ 别名族（zio-host）**：15 个 `rs/*` 与 `host/*` 同实现绑定——同一策略、同一能力执法、同一诊断词表；缺面 unbound 不说谎。
- **zio-lang（pyo3 0.30.1，Python 反向）**：`zio.eval(source)`、`zio.Session`（eval/eval_capture/reset，直持 EvalContext 对齐 wasm ZioSession 模式）、`zio.ZioError`；默认零授权（ModuleRoots 空 + CapabilitySet 空）；maturin venv 实测通过。
- **zio-cli feature gate**：`js-engine` / `host-platform` / `py-bridge`（默认全开）——语言面永远完整，引擎族按构建选择；`--app` 无 host 面时显式拒绝。
- js/ 在 wasm 与 native 是两个如实分立的家族（签名冲突，统一挂 ZIO-030/031，issue #32）；设计坐标见 docs/design/ffi.org。

### 实测与流程

- **tools/mcp_live_test.mjs**：零依赖 MCP 实测（initialize/tools/list/多轮修复流/多能力会话/预算熔断/会话拆除），11 断言全绿；抓出 Session 文件基座 per-run 重建缺口（issue #31）。
- **仓库收敛**：dev 分支四面退役（zio/外层/groiz/loom），CI 与部署文档收敛 main-only，发布走 `v*` 标签（0.5.0 起生效）。
- 修复 install.sh debug 档在 bash 3.2 的空数组展开崩溃（验收实测发现）。

## 0.5.0 — 2026-11-15

主题：**文档平台**——docs/{design,manual,blog} org 统一、交互面四编辑器统一补全、函数地图、积木工坊，查询面（L7）真正落地；同时仓库流程收敛为 main-only + 标签发布（dev 分支退役）。

### 查询与文档（L7 真正落地，勘误见 0.3.0 节）

- **native 元数据全覆盖**：152 个 root native + 33 个内部面 callable（`compiler/*`、`interpreter/*`、`read-syntax`、`syntax->data`、`zio-meta-*`）全部携带 `params`/`rest`/`doc`/`category`；`(apropos "" …)` 全量 `documentation: available` 由合同测试钉死。
- **特殊形式文档表**：44 个特殊形式全部附真实签名与文档。
- **`(doc 'sym)` 原语**：打印符号文档（native/源码函数/宏/特殊形式均可查）。
- **Lisp-2 查询修复**：`describe-symbol`/`help`/`(doc)` 按 ADR-044 callable 次序解析（函数槽优先、值回退）——修复后 stdlib 的 defun 面可查询；文档提取的 `definition_name` 补认 `defun` 头（0.4 主面此前全部漏提取）。
- **wasm `eval_capture`**：`ZioSession.eval_capture(code) → {value, output, error}`——`println`/`print` 输出可被宿主捕获，浏览器 REPL 面板不再把 help 文本写进 DevTools console；`eval()` 行为不变。

## 0.4.0 — 2026-11-13

主题：语义级大版本——**Lisp-2 双命名空间与 defun 主面**（ADR-044）、**perform/handle 计算效应与 VM Fiber 调度器**（ADR-043）、CL 极性进核心、defun 双参数形态。迁移一句话：**defn 用户零动作**（defn 是永久别名，行为逐位不变）；新代码库级函数定义用 defun。

### 语言

- **Lisp-2 双命名空间（ADR-044）**：绑定环境分函数槽与值槽。头位解析序＝词法函数绑定（flet/labels）→ 全局函数槽 → 值回退 → 类型化拒绝。**defun 名**（新主面）：词法变量绑定不遮蔽头位调用（`(let [f 42] (f 1))` 仍调函数——Lisp-2 性质）；裸值引用类型化拒绝并提示 `#'`。**defn 名**：Lisp-1 行为逐位保留（let 遮蔽头位、裸名可作值传递）。
- **`#'x` / `(function x)`**：函数槽读，defn 名经值回退仍可引用；`#'(fn …)` 是 lambda 值。新增 `funcall`（调用函数值）与 `function?`（判别）。
- **defun 双参数形态**（语法不相交二选一）：向量形态可写多个子句（case-lambda，按 arity 首匹配，零匹配发 `no-matching-arity`）；括号形态支持 `&optional`（initform）／`&rest`／`&key`（CL lambda-list 核心解糖）。错误分型四类，三面同串。
- **flet / labels**：函数命名空间词法绑定——槽位全部预留后闭包才编译，labels 绑定体内可自递归与相互递归。
- **defvar / defparameter / defconstant 进核心**（CL 极性）：已绑定不重置／每次重置／名须符号。cl.zio 同名宏退役（核心原生接管，形状差异逐项吸收）；cl.zio 保留 labels/flet/dolist/prog1/ignore-errors/when-let/if-let。
- **宏双写两槽**：defmacro 同时安装函数槽与值槽——头位/`#'` 通道与全部旧值通道均可用。
- **and/or 双身份**：头位调用是 Rust 特殊形式（短路求值）；`#'and` 值调用走 core.zio defun（全参求值、不短路）——`(and a b)` 短路与 `(apply #'and …)` 两种身份语义分立。
- **特殊形式表 37 → 44**：新增 defun/flet/labels/defvar/defparameter/defconstant/function。

### 效应与调度（ADR-043）

- **perform / handle 计算效应**：`(perform (op args…))` 沿动态前缀查找 `(handle body ((op pat… resume) …))` 子句，模式匹配成功后 handler 体继续，`resume` 是普通可调用（funcall 即续行其余 body）；未处理效应类型化拒绝（unhandled-effect 域）。挂起点按 ADR-032 冻结形状处理——不跑 cleanup、动态 extent 不弃置，恢复点续行。多 pending 按完成序 LIFO 交付；perform 零挂起 fast path 锚点无回退。
- **VM Fiber 调度器**：`(scheduler-new)` → `scheduler-spawn!` / `scheduler-run!`（协作式驱动到 quiescent，返回完成 fiber 数）。注册效应（内建 sleep/yield）无 handler 命中时 fiber 级 park——sleep 按到期唤醒、yield 轮转让出；未注册 op 仍类型化拒绝，handle 命中时调度器不参与（两链独立）。同线程纪律（ADR-014），zio 类型不外泄宿主执行器，不绑 Tokio。
- **Scope/取消树**：`(scope-new sched parent)` 成树，`scope-cancel!` 沿子树标记取消并**收割** parked/ready fiber（其恢复永不发生）；`scope-exit!` 脱离子树（退出后读作新鲜单元）；`scope-enter!`/`scope-exit!` 与 dynamic-wind 语义对接——取消点在 wind extent 内时 after-thunk 必跑。
- **字节码合同 49 → 53**：EffectHandler / Perform / EndEffectHandler / DeliverPending 四指令进 VM 与 serde 序列化（三件套：rename + 探针 + 变体数断言）。
- `funcall` / `apply` 对 Continuation 值走续体 transfer；宏值作 HOF 实参仍类型化拒绝（不受续体通道影响）。

### 自举与语料

- bootstrap 资产（compiler/evaluator/core/expand/reader/analyze）313 处 defn → defun 翻面，self-build 字节相等；库内 HOF 实参位自引用全部 `#'` 化。
- 站点语料、book（sicp-guide 全部示例、syntax-reference）机械迁移完成；syntax-reference 补齐 Lisp-2/双形态/defvar 家族/flet/labels/function 文档。

### 性能

- 0.4 全程主锚点 vm_execute 三项（sum_loop / recursion / macro）全部为改善（终树：−2.05% / −1.95% / −5.97%，±2% 门内）；perform 零挂起 fast path（S1 引入的 DynFrame::EffectHandler + pending 检查）无回退。

### 已知边界（如实声明）

- perform 在 wind before/after thunk 或原生 HOF 回调内无法到达 handle 出口（嵌套 run_loop 捕获边界）——类型化拒绝，S3+ 检讨；活动子句内 pause 丢弃 pending_resumes（对齐挂账）。
- 编译面 defconstant 无异值重定义检查（B4.1 挂账）；编译面 defvar 的 initform 在已绑定时仍求值（文档化分歧）。
- 元循环面 flet/labels 臂待补（编译面完整）；VM 面 catch 三元 e 绑定在 slot-resolve 错误路径失效、AST 面 make-instance 不可用——均为 0.3 预存在缺陷（plan/audit-remediation.md）。

## 0.3.0 — 2026-11-11

主题：语法完备、特性覆盖、开发可用——落地页交互式文档与函数地图随本版发布。

### 语言

- **多 arity 函数**：`(defn f ([x] …) ([x y] …))` 与 `(fn ([…] …) …)` 按实参数分发；零匹配报类型化 arity 错误（含期望 arity 集合）。（L1）
- **解构**：`let` 与 fn 参数支持向量模式 `[a b & rest :as all]`（含嵌套）与 map 模式 `{:keys [x y] :as m}`。（L1）
- **字符串库**：`str-upper` / `str-lower` / `str-capitalize` / `str-replace` / `str-index-of` / `subs` / `str-reverse`（按 char 而非 byte）。（L2）
- **stdlib 修复**：`partial` 修复（`((partial + 1) 2)` → 3）；`first`/`rest`/`last`/`count` 对 nil 安全；`nth` 越界消息含真实索引；`take`/`drop`/`filter` 向量入向量出；`map` 支持多集合。（L3）
- **Common Lisp 形状兼容层** `libs/std/cl.zio`：`defun` / `defvar` / `defparameter` / `labels` / `flet` / `dolist` / `prog1` / `ignore-errors` / `when-let` / `if-let` 等，语义差异点逐项文档化。（L4）
- **语义修复**：`set!` 未绑定符号类型化拒绝（原静默创建）；`(catch type e body…)` 三元形状绑定 `e`（保留 `*error*` 兼容）；宏展开错误 span 回落调用处（原指向展开器源外位置）。（L5）
- **续体边界显式化**：跨顶层 form 调用续体从静默错误行为改为类型化错误（"continuation escaped its run"）；单 form 内 call-cc 语义不变。（L6）

### 探索与文档（开发可用）

> 勘误（0.5-dev）：本节为骨架期提前写入，L7 实际未随 0.3 交付（台账 plan/release-0.3.md 状态 pending）；真正落地见上方「未发布（0.5-dev）」节。

- **native 元数据全覆盖**：132 个 native 全部携带签名与文档，`help` 对所有 root 可见符号可用。（L7）
- **特殊形式文档表**：37 个特殊形式在注册表附签名与一句话文档。（L7）
- **探索原语**：`(doc 'sym)`、`(exports 'mod)`；`apropos` 覆盖已加载模块符号；`def` 值绑定与模块级文档提取。（L7）

### 文档与站点

- 落地页文档语料全量重写为 org-mode：入门 / 教程 / 语法参考 / 语言参考 / SICP 指南 / 内置库 / 参与开发。
- **交互式代码块**：页面所有 zio 示例可编辑、可执行（浏览器内真实 WASM 引擎），输出显示在代码块下方；整页共享一个会话，底部常驻 REPL 与代码块互通定义。
- **函数地图**：全量符号（函数/宏/native/特殊形式）可搜索、按类型过滤、看示例并直接运行；符号数据由 `;; doc:` 源码注释构建期导出。
- 形状决策全项文档化：`~`/`~@` 准引用记号（非 Clojure 的 `,`）、`017` 为十进制、无点对与分数、`#{}` 打印形状、`catch` 形状、`format` 占位符、`monotonic-ms` 原点等。

### 性能

- 主锚点 vm_execute_precompiled/sum_loop_unit 全程链 1365 → 431 ns/iter（含二轮 SICP 重构 18 commit：调用协议改造、调用点缓存、Value 32B 装箱、RunState 拆分、fuel 块计费）；bench.sh 冷窗 sum_10M 2469 → 1337ms、fib_30 843 → 670ms。
- 本版无性能回归（0.3 切片逐一对照锚点 ±5% 内）。

### 已知边界（如实声明）

- call-cc amb 嵌套跨帧回溯有恢复点异常——CPS amb 是正式路径（SICP 指南 S7）。
- `#tag` tagged literal、ratio、setf、optional/:key 参数、docstring 形状：本版明确不支持（理由见语言参考）。
- wasm 引擎包随提交重建；页面引擎 URL 携带构建戳防陈旧缓存。

### 升级

- 0.2.x → 0.3.0：`set!` 未绑定符号从静默创建改为报错；`catch` 形状扩展向后兼容。其余可观察差异见上。
