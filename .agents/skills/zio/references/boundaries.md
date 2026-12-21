# 边界与红线（ADR-004/009/010/018/019/020/025，spec/13-ffi-embed.org，core-boundary.org）

## 1. 仓库四层边界（ADR-025 + AGENTS.md）

| 目录 | 放什么 | 不放什么 |
|---|---|---|
| `langs/` | 语言语义（`langs/core` 是唯一可信内核） | 应用逻辑、领域包 |
| `libs/` | 领域中立内置包：std / numa / rill / interop / zio / pkg / plugins | 领域包（agent 编排 loom 是独立仓库）、学习评价、发布治理、PLC 数据、UI |
| `contribs/` | 可信宿主 / 引擎 / 传输 / 编辑器、绑定与平台探测（native/{host,js,py,proc,c-embed}、language-server、python、tensor、platforms/esp32）、npm 适配（node/）、发行打包模板（packaging/） | 语言语义 |
| `apps/` | site / server / 自举 LSP 源码（lsp/main.zio） | — |

三档归属判据（ADR-025）：
- **A 档 Rust 可信内核**：只留最小不可替代原语、内存安全、经基准证明的性能快路径（快路径必须有行为合同证明与 Zio 实现等价）。
- **B 档 Zio 自举**：凡能由既有原语与可装载 Zio 库/宏表达的（编译器前端、宏层、标准库、包工具、测试框架、文档/LSP 工具链）一律 Zio 化。
- **C 档 contribs/**：平台与外部生态桥接。
- 工具链从发行根独立装载并先自检，用户项目不得覆盖工具同名模块；Zio 等价实现通过同一批合同测试后同批退役重复的 Rust 实现。

core-boundary 三红线：① 堆对象布局 / GC 根集 / 字节码与续体快照 / 能力授权与句柄防逃逸 / ABI 边界 → 必须留在 Rust 内核；② 不触及内存安全的语法展开、容器编排、格式化、文档内省、纯文本数据格式、工具链逻辑 → 上移 Zio 层；③ 计算密集、安全敏感、大块 Buffer 跨界的生态库 → 不进 zio-core，经 Effect / Protocol 对接平台 Provider。

## 2. FFI 四红线（ADR-020；R-FFI-01..09）

### 2.1 显式能力授权（fail-closed）

- `CapabilitySet` 位集是**唯一**授权机制，会话构造时授予，harness 自身永不授予。
- 能力门控的名字**始终绑定**：缺授权时调用点报 `capability denied: …`，绝不伪装为 `symbol not found`。启动器侧错误（未知 `--grant` 名）在运行前拒绝。
- `require` / `import` 不隐式授予任何能力，模块不携带能力；子任务授权只能缩小不能扩大（ADR-010）。
- 反向嵌入默认零授权：`ModuleRoots` 空、`CapabilitySet` 空；需要能力由嵌入者显式授予。C 库的文件/网络/进程/环境变量能力必须走既有 Capability 路径，C 面不得成为后门。
- `rs/*` 别名与 `host/*` 绑定同一实现，别名不新增能力。
- 外部能力注入**不是** OS 沙箱；不可信原语/FFI 配合 `ProcessPoolSupervisor` 进程级隔离（超时 `SIGKILL` 兜底）。
- 用户 Handler 可拦截、模拟或缩小权限，绝不可绕过宿主能力与路径/网络端点校验（建连、监听、接受分别校验对端/来源）。

### 2.2 粗粒度数据

- 跨界只走大块 Buffer / 标量：zlib/zstd/zip/tar、TLS、SQLite/Postgres、正则、BLAS/Tensor 一律外置为宿主 Provider，经 Effect/Protocol 分层对接，严控跨界频率。
- 外语模块边界：**标量自动转换、复合值为不透明句柄**（如 `#js<engine>:<slot>`）；身份与复制由显式转换（`js->zio` / `zio->js`、`ffi/get` / `ffi/set!` / `ffi/invoke` / `ffi/new`）划定，不做隐式深转。native QuickJS profile 入参 list/vector → 新 JS 数组、string/keyword 键 Map → 新 JS 对象（复制不共享），键冲突与超深嵌套类型化拒绝。
- C 面 Tier1 允许集仅限**显式声明**的整浮标量、NUL 结尾字符串、字节缓冲、不透明指针句柄；struct / union / 变长数组 / 函数指针 / 位域 → 类型化拒绝并指向包装包。不按 C 名称自动映射。
- 出站 C ABI：构建期校验包装签名、布局与所有权并生成桥接代码；运行期动态装载未经验证的任意路径原生库默认禁用。

### 2.3 续体屏障（Continuation Barrier，ADR-019 / R-FFI-07）

- 所有跨宿主调用边界（宿主调 Zio、Zio 经 native 面调宿主回调）都是 barrier 域；域内捕获的续体打 `boundary` 标记。
- **唯一被拒绝的动作**：在 barrier 域内捕获的续体，于该域退出后被调用。域内捕获、域内同步续体转移、回调正常返回与错误传播都合法。
- invoke 点清单必须完备：`exec_call`、`call_value`、`call` / `apply`、局部 `resume` / `#'resume`、`resume-with`、`throw-to`、`discard`。新增可调用或恢复通道必须进清单。
- 拒绝形状：`{:type :continuation-barrier :boundary <入口>}`，入口词表 `:host-callback` / `:js-callback` / `:py-sidecar` / `:wasm-export` / `:c-callback`。
- C 回调必须在原 VM 线程同步执行（Tier 1 禁跨线程回调）；外部异步回调重入时严禁在外部线程直接触碰 GC 句柄或续体，只能投递纯宿主载荷 + `request_id` 到原 VM 线程队列。
- 新增宿主回调入口必须四面齐备（捕获标记 / invoke 拒绝 / 错误形状合同 / 表示边界）才可注册。
- VM 调用帧常驻堆上；跨不可重入宿主帧不捕获、不重入续体。会话暂停句柄绑定会话、运行 ID、代际与有效期，严格限原 VM 线程恢复；活动栈 / 续体 / 暂停快照不可序列化进镜像。

### 2.4 确定性释放

- C 分配的对象**不由 GC 释放**：必须绑定显式释放函数；句柄在 Zio 侧是不透明值，释放后使用报类型化错误；句柄不得进入 `.zioge` 镜像。
- `Extent` 统一资源释放：`(:cleanup :once :reentry :deny)` 用于 `with-open` / `with-file` / `with-lock` / `with-transaction`，释放后重入报 `continuation-reentered-released-resource`；退出钩子期间禁止挂起；预算耗尽优先于用户捕获；清理错误折叠为 `WithCleanupError` 且原错误在前。
- `.zioge` 镜像只含受限纯数据清单、字节码模块与静态资产；不含活动栈、文件描述符、外部句柄、生产凭据或隐式授权；必需资源缺失即拒绝启动。
- I/O 异步边界：仅 `FSOpen`（`:create-new` 除外）、目录元数据、文件读写提交有界磁盘队列；`StreamFlush` / `StreamSeek` / `StreamClose`、`:create-new`、`FSRename` 原子提交点与清理钩子内调用保持同步；后台线程只收发纯数据与 `request_id`，由原 VM 线程独占裁决完成与取消。
- 不可抢占的 native 调用必须如实记录限制；fuel、deadline/取消、递归深度、进程隔离分别记账与验证，不能互相替代。

## 3. 调度红线（ADR-010）

- **Share-Nothing**：绝不跨线程共享可变 VM 堆；已启动 Fiber 绑定创建它的 VM 线程；跨线程/进程/节点的调度单位永远是未启动 `TaskSpec` 或消息，绝不迁移活动栈或续体。
- 跨 Isolate 传值遵循 `Transferable`：Tier A 整图脱堆不可变零拷贝；Tier B `transfer!` 独占转移（原主置 `:detached`）；Tier C 纯数据深拷贝；闭包 / 续体 / 活动句柄 → `NotTransferable`。
- Channel 与邮箱默认有界背压；`TaskScope` 绑定独占 `Extent` 实现结构化并发与取消收割。

## 4. GC 与写屏障面（ADR-018）

- 每运行时实例独占堆注册表，非移动 `Gc<T>` 句柄 + 可达图追踪回收引用环；挂起 Fiber、暂停快照与宿主句柄是显式外部根。
- 写屏障义务面**只有**可变单元：Env、Object 槽、Future、Channel、Package、`update-class` 事务单元、文档侧表。新增可变单元必须入表。立即值与不可变结构共享集合免写屏障。
- 堆回收、外部资源清理、GC 与线程安全分别设计，不互相冒充。

## 5. MOP / 宏 / Shape 不得扩权

- `defmethod` 可见即可扩展（函数槽按名字解析），但 MOP 只覆写行为不篡改实例物理槽布局；动态 `Layer` 注册表归会话独占，不用进程级全局表。
- 宏展开受独立预算限制，不借展开获取宿主运行期授权（ADR-004）。
- Shape 兼容层只允许别名再导出、方言宏与 prelude 遮蔽，不得修改命名空间、真值性、数值塔、相等协议或 Reader 语法。
- 候选代码、库、宏和 MOP 不得自行扩大文件根、可执行文件、环境变量或其他 grants。

## 6. 归属速判

| 要做的事 | 去处 |
|---|---|
| 新特殊形式 / Reader 语法 | 先在 `docs/design/adrs.org` 立决定；18 核心已冻结，优先宏化 |
| 语法糖、容器编排、格式化、内省 | Zio 层（`libs/` 或 `langs/core/assets`） |
| 堆布局、GC、续体快照、能力执法、ABI | `langs/core` Rust 内核 |
| zlib/TLS/SQLite/regex/BLAS | 宿主 Provider（`contribs/`）经 Effect/Protocol |
| 平台桥接（JS/Python/C/WASM/ESP32） | `contribs/` |
| 设计/动机 vs 用法 vs 进度 | `docs/design/` / `docs/book/` / `docs/plan/` |
