# Zio Toolchain Modules (`toolchain/`)

本目录承载非运行时标准库的工具链与协议编排模块（TASK-25 / Cut 41），与 `libs/` 物理分离：

- `toolchain/pkg/manifest.zio`：`package.zio` 声明的只读校验规则（由 `zio-lang` CLI 通过 `package-manifest.zio` 编入，在空模块根下运行）。
- `toolchain/plugins/procs.zio`：NDJSON 子进程 worker 编排 capability pack（底层复用 `libs/zio/io.zio` 与 `libs/zio/proc.zio`，授权仍由启动器显式授予）。

## 单向四层依赖边界（`libs/` vs `toolchain/`）

1. **Layer 0 — Prelude**：`langs/core/assets/std/{core,hof}.zio`（零外部模块依赖）
2. **Layer 1 — 核心协议库**：`libs/zio/*`（`zio/io`、`zio/proc`、`zio/http`、`zio/json`、`zio/archive`、`zio/shape/cl`，只允许依赖同层 `zio/*`）
3. **Layer 2 — 通用标准库**：`libs/std/*`（只允许依赖 `zio/*` 与 `std/*`）
4. **Layer 3 — 领域扩展库**：`libs/{numa,rill,interop}/*`（只允许向下依赖）
5. **Toolchain**：`toolchain/*` 与独立工具链 crate（`langs/zioge`、`langs/cli`），绝不反向被 `libs/` 依赖。
