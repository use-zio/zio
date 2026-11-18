# zioge 战役 P3/P4 验收记录

- 日期：2026-11-17。
- revision：`feat/zioge-live-exploration` @ `42e8b3b`（P3 合并）→ `9e0546d`（P4 合并）。
- 工作区限定：主 checkout `/Volumes/Data/Projects/zios/zio`；P3 由 agent 在 `/Volumes/Data/Projects/zio-p3-wt/p3-external`（`feat/zioge-p3-external`，5 commit）、P4 由 agent 在 `/Volumes/Data/Projects/zio-p4-wt/p4-lifecycle`（`feat/zioge-p4-lifecycle`，6 commit）交付，主会话逐个复核 diff 范围 + 独立复验关键门后合并。环境：macOS arm64（M4）、rustc/cargo 1.99.1。
- 全量门口径沿用：`RUST_MIN_STACK=134217728 cargo test --workspace --all-features --exclude zio-lang`（zio-lang 排除＝预存在 pyo3/libpython 环境缺口，见 2026-11-17 P1/P2 记录）。

## P3：外部契约与提供者（agent 交付，42e8b3b 合并）

交付（5 commit，13 文件 +5251/−91）：manifest `:external` 类型化（五 kind 受限字段表、fail-closed、emit→parse 固定点）；`langs/core/src/bindings.rs`（受限 Zio data 绑定文件，provider 值域冻结，不含敏感值）；`contribs/native/host/src/providers.rs`（env 白名单注入、archive 摘要+安全解包挂载、secret 不透明 ZosObject 句柄、public-key PEM/DER 材料验证+指纹身份、SQLite READ_ONLY 三类状态检查、PostgreSQL BEGIN READ ONLY+凭据脱敏）；**tar.gz 安全解包收敛 core 共享防线**（`archive_tar.rs`，`zio pkg` 委托同一规则——新增 NFC/反斜杠/控制字符拒绝，pkg 合同 9 项不回退）。

当轮实跑（主会话独立复验，全部 exit 0）：external_contract 12、zioge_contract 12、provider_contract 25（含同一镜像两套绑定端到端）、package_manager_contract 9、vfs 24、workspace build + wasm check。

**边界与挂账**：
- PostgreSQL 真实例集成**未运行**：docker daemon 已启动、registry 认证可达，但 blob CDN 下载无流量（两次尝试 15+ 分钟零增长）；夹具 120s 有界等待后如实跳过并打印「未运行，待环境」，未伪造。provider 代码与单元合同（驱动/provider 不匹配、连接失败类型化、凭据脱敏断言）已实跑。**该缺口未验证前，计划 §12「数据库」行的 PostgreSQL 侧不记完成**——恢复路径（真实网络环境或本地镜像源）具备后补跑。
- 钩子墙钟 timeout 未交付（仅步数预算）——P4 记录同此边界。

## P4：生命周期与 CLI 切换（agent 交付，9e0546d 合并）

交付（6 commit，19 文件 +4138/−132）：

1. **`zio image check APP.zioge --bindings ENV`**：容器校验→契约解析→绑定解析→逐条只读检查（env 存在性/类型、archive 摘要+临时 staging 验证、database READ_ONLY 三类状态）→三态清单（ready/skipped/failed，failed 带 provider 错误类别）→必需项失败非零退出；staging 零残留；凭据脱敏。
2. **`zio image prepare ... [--prepare-root DIR] [--authorize-destructive]`**：操作计划先行（create/expand/import/migrate/bind-time 分类）→非破坏执行→破坏性动作无旗标拒绝且文件字节不变→幂等（二次运行零执行）→结尾用 P3 checker 自验证；**无 provider 路径的动作（版本迁移/快照恢复/业务行导入）即使授权也拒绝**。
3. **`zio image run APP.zioge --bindings ENV`**：前置验证 fail-closed 不准备（缺资源→missing-required-resource，无任何副作用）→恢复→**恢复钩子**（manifest `:hooks` 类型化形状 `{path sha256 order depends}`、depends 支配 order、每钩子 1M 步预算、失败=就绪失败+逆序清理）→env 白名单注入→归档挂载→入口执行（app=`(:entry)`；env=`--eval` 或首 root）。
4. **产物切换**：save 默认 `.zioge`（`.zio-image` 只留转换边界）；`zio build` 接受 `.zioge`（EntrySpec::Image 携带容器字节，ZIOBNDL1 footer 机制不变，browser/wasi 同机制）；harness `Session::run_image` PK 分派；MCP `run.image_path` 切 `.zioge`；**legacy run/inspect 拒绝并指路 convert**（旧名只留历史与转换边界）。
5. **smoke 全链迁移**：`tools/smoke-toolchain-artifacts.sh` save→inspect→run→canary→grant→compile→native/wasi bundle 全部 `.zioge` + legacy 边界段实跑。

当轮实跑（主会话独立复验，全部 exit 0）：**image_lifecycle_contract 18**（真实 CLI 子进程+临时目录）、zioge_contract 17、mcp_contract 9、bundle 10、harness 22；agent 侧全量门 78 套件全绿 + smoke 链 exit 0 + 端到端 17 步链路（save→inspect→check A 缺库→prepare A→幂等→check A/B→run eval→归档读→fail-closed→legacy 边界→convert→build→独立运行）。端到端抓得并修复一个真缺陷：marker 列未声明时 prepare 留半成品库——现计划期拒绝+执行失败清理（合同第 18 项钉住）。

**边界与挂账**：钩子墙钟 timeout（步数预算已交付，观察器 deadline API 为 crate-internal）；CLI save 无 --kind/--entry/--hooks 旗标（app/钩子容器走 SaveSpec API 装配，run 消费面已实现）；prepare 种子动作仅交付 SQLite（PostgreSQL 只读检查由 P3 checker 覆盖）；站点 wasm bundle 未刷新（禁触区，归站点工作包）。

## 合并树集成门

| 门 | 结果 |
| --- | --- |
| 42e8b3b（含 P3）全量门 | exit 0，75 套件 / 942 passed / 0 failed |
| 9e0546d（含 P4）全量门 | **exit 0，78 套件 / 1005 passed / 0 failed**（`RUST_MIN_STACK=134217728 cargo test --workspace --all-features --exclude zio-lang`；含 P3/P4 后的自举固定点全链重跑） |

## 未做与边界

- paca 未挂载，未更新在线任务状态。
- P6（内容与实验协议）是下一主线切片；PostgreSQL 集成与钩子墙钟 timeout 挂账如上。
