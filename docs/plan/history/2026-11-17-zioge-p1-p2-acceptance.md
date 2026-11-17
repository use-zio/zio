# zioge 战役 P1/P2/P5-s1/P1c 验收记录

- 日期：2026-11-17。
- revision：`feat/zioge-live-exploration` @ `aea318c`（P1）→ `3f215fb`（P2 ff 合并）→ `ddde280`（P5-s1 合并）→ `1caf37e`（P1c）。
- 工作区限定：主 checkout `/Volumes/Data/Projects/zios/zio`；P2 由后台 agent 在独立 worktree `/Volumes/Data/Projects/zio-p2-wt/p2-vfs`（分支 `feat/zioge-p2-vfs`，基于 aea318c）交付并 ff 合并；P5 agent 在 `/Volumes/Data/Projects/zio-p5-wt/p5-docs` 并行进行（文档统一，与本记录切片无文件交集）。用户品牌 WIP（favicon/Base.astro/brand/）全程未触碰。
- 环境：macOS arm64（Apple M4）、rustc/cargo 1.99.1。
- 全量门口径：`RUST_MIN_STACK=134217728 cargo test --workspace --all-features --exclude zio-lang`。**zio-lang 排除原因（预存在环境缺口，2026-11-16 已核）**：`--all-features` 下 pyo3 dylib 测试链接缺 Python 符号（Xcode CLT Python 无 libpython dylib），在 e8f4fa0（P1 之前）复现，与本战役改动无关；maturin 发布路径（extension-module）不受影响；修复归发布/平台工作包。

## P1：zioge 容器与快照缺口（aea318c，主会话实施）

交付：`langs/core/src/archive.rs`（确定性 ZIP 容器）、`langs/core/src/image/zioge.rs`（manifest + save/open）、`restore.rs` 三项合同修复（runtime major.minor 兼容规则、fn_index 编址、编译宏恢复）。依赖新增：zip 8.6（default-features=false + deflate-flate2）、flate2 rust_backend、sha2、unicode-normalization。

当轮实跑（全部 exit 0）：

| 门 | 命令 | 结果 |
| --- | --- | --- |
| 新合同 | `cargo test -p zio-core --test archive_contract` | 13 passed |
| 新合同 | `cargo test -p zio-core --test zioge_contract` | 11 passed |
| 回归 | `cargo test -p zio-core --test image_contract --test harness_contract` | 23 + 22 passed（image_contract 版本失配断言按 ADR-045 决定 5 翻转为 "runtime compatibility mismatch"） |
| 回归 | `cargo test -p zio-cli --test bundle_contract --test modules --test package_manager_contract --test example_contract` | 10 + 2 + 9 + 2 passed |
| 全量门 | `cargo test --workspace --all-features --exclude zio-lang` | **73 套件 / 903 passed / 0 failed，exit 0** |

关键行为证据：zioge roundtrip 闭包行为保真（`(c1 7)`→17）；篡改 snapshot 字节 digest mismatch 拒绝；kind env/app×entry 一致性双向拒绝；emit_manifest→parse_manifest 固定点；同名无名编译函数（匿名 lambda）经 fn_index 恢复并可调用；编译宏恢复后 `compiled.is_some()` 且 `(twice 7)`→14（未展开会是 not-a-function 错误）。

## P5-s1：文档统一（agent 交付，ddde280 合并，主会话复核）

交付（5 commit，33 文件 +1155/−722）：`#+DOC_FORMAT:` 头（org/markdown、块级覆盖、未知值类型化报错带 span）+ describe `:doc-format` 字段；`;; doc:` 前缀退役为同义剥离（force-include 移除——行为变化：文件头位置的注释块不再因前缀变成定义文档）；全仓 631 处迁移 631→0；站点提取器 defun 入面修复（std-core 参考页 15→78 符号）+ DOC_FORMAT 透传；symbols.json 运行时导出重建（326 符号）。

主会话复核（范围核对无越界；query_contract 26 + stdlib_surface_contract 43 独立复跑绿）：agent 的核心证据为**迁移前后 326 个符号 doc 文本逐字节一致**（迁移前用 e8f4fa0 CLI 抓全量 dump 对比），self-build --verify exit 0（debug 实跑 ~25 分钟）。markdown 仅声明/剥离/透传层——正文语义属 DocRecord 模型，不宣称完整。s2（提取语义单一权威）评估后未实施：运行时模块面仅覆盖 2/10 libs 文件（仅 cl.zio、rill/cli.zio 有模块入口），硬切会成 JS 正则仍主导的半成品——挂账，需先立「per-file DocRecord 导出协议」设计片。

## P1c：镜像携带源文本（1caf37e，主会话实施）

交付：`ModuleRecord.source_text`（保存时捕获文件模块全文）；restore 提交阶段按记录文件名重注册源文本 + 对全部恢复 artifact 的 provenance 执行 `bind`——wire 本就内嵌源文本（`to_wire` 的 `source` 字段），只缺登记，describe 的身份校验自此在恢复上下文成立。合同 `restored_modules_answer_doc_queries_without_source_checkout`：文件模块 require→save→restore→`(describe-symbol 'helpers/twice)` 携带 doc 文本与 source 位置。回归门：archive 13/harness 22/heap 7/vfs 24/image 23/package 28/bundle 10/modules 2 + wasm check 全绿。

实施中发现的预存在缺口（已记 issue #53）：内联 `(module :export ...)` 在 VM 路径 exports 为空且限定调用失败（AST 路径正常）——文件模块可用约定是顶层 `(export ...)`（modules.rs 合同所测）。

## P2：资源文件系统（agent 交付 + ff 合并，主会话复核）

交付（8 commit，15 文件 +1912/−38）：BufferIoHost 字节化 + `read_file_bytes`/`write_file_bytes`/`read_resource`/`list_resources` trait 方法（默认类型化拒绝）+ 类型化 `ReadOnlyPath`/`QuotaExceeded`/`EncodingError`；`langs/core/src/vfs.rs` 组合层（MirrorMount 只读挂载 + VfsHost 归一路由 + ExternalMount + `Session::with_mounts/with_workspace`）；native `slurp-bytes`/`spit-bytes`/`resource-slurp`/`resource-list`（带 NativeMetadata，natives 147→151）；`ModuleRoots` 拒绝非 NFC 模块名；`contribs/native/host` `external_mounts` 外部挂载适配（P2-b）+ `mount_contract`。

主会话复核（范围逐文件核对：无 image/**、query_metadata、site、CHANGELOG/plan 越界；engine/interpreter 仅穷举 match 补臂）：

| 门 | 命令 | 结果 |
| --- | --- | --- |
| 新合同 | `cargo test -p zio-core --test vfs_contract` | 24 passed |
| 新合同 | `cargo test -p zio-host --test mount_contract` | 4 passed |
| 回归 | `cargo test -p zio-core --test zioge_contract --test archive_contract --test harness_contract --test image_contract`（合并树） | 11 + 13 + 22 + 23 passed |
| wasm 面 | `cargo check -p zio-core --target wasm32-unknown-unknown --features wasm`（agent 实跑） | exit 0 |
| 状态 | `tools/project-status.sh` 重生成 + `--check` | **948 tests / 151 natives / 10 crates，ok** |

## 合并树集成门（P1+P2+P5-s1+P1c，1caf37e）

| 门 | 命令 | 结果 |
| --- | --- | --- |
| 全量 | `RUST_MIN_STACK=134217728 cargo test --workspace --all-features --exclude zio-lang` | **exit 0，75 套件 / 942 passed / 0 failed**（73 基线 + vfs/mount 两套件；含 P1c 与 P5 后的自举固定点全链重跑） |

关键行为证据（agent 实跑，合同钉住）：镜像命中返回字节、未命中是不存在错误且**绝不回退宿主文件系统**（合同以真实存在的宿主文件反向钉住）；写挂载路径类型化 ReadOnlyPath（与条目存在无关，由挂载决定）；资源读取不需 FileRead（空能力会话 `resource-slurp` 可读、同路径 `slurp` 被 FileRead 拒）；配额覆盖文本+字节写；`require` 不从镜像资源区加载代码（数据面可见、代码面不可加载）；挂载点段边界匹配（`/mirror` 不吞 `/mirrorx`）。

## 未做与边界

- P1c（镜像携带文档元数据）：等 P5 落地（避免 query_metadata API 并行冲突）。
- CLI 层：`zio image` 仍是 save/inspect/run 旧命令面，check/prepare/convert 与 zioge 容器接线归 P4（本记录未动 `langs/cli/src/commands.rs`）。
- 外部挂载拼写边界：授权目录按宿主真实拼写授予，非 NFC 拼写被 VFS 路径规范拒绝（macOS NFD 目录需启动器以 NFC 拼写授予）——ADR-046 路径规范的一部分。
- paca 未挂载，未更新在线任务状态。
