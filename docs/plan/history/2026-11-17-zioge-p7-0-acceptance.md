# zioge 战役 P7-0 验收记录：构建产物身份

- 日期：2026-11-17。
- revision：`feat/zioge-live-exploration` @ `e72a494`（core 契约）→ `6178a01`（ADR 与发布流程）→ `a84a09d`（站点与 npm 侧合并）→ `83db0ef`（env::set_var unsafe 修复，全量门抓到）。
- 工作区限定：主 checkout `/Volumes/Data/Projects/zios/zio`；站点与 npm 侧由 agent 在 `/Volumes/Data/Projects/zio-p7-wt/p7-site`（`feat/zioge-p7-site`，6 commit）交付，主会话复核 diff 范围 + 独立复验各门后合并。环境：macOS arm64（M4）、rustc/cargo 1.99.1、bun 1.3.14、node 26.13.0。
- 决定：ADR-049（`docs/design/adrs.org`）。

## 背景与取舍

用户要求「构建的产物中要包含版本，分支和时间，界面上能够显示」。核对现状发现身份是分裂的：CLI 有 `zio version`（编译期注入），站点有独立的 `getBuildInfo`（构建期推导），而**产物本身不带任何身份**——`zio build` 的 native／browser／WASI 载荷只有 {format, version, entry, modules}，WASM 引擎与 npm 包同样不声明自己由哪次构建产生。

这不只是展示问题。P7-d「缓存与多镜像选择」要求 HTML／WASM／脚本／索引／实验基线固定同一摘要，§8.3 要求「禁止旧 HTML 配新引擎」——**绑定需要产物内部的身份**，而不是服务端环境代答。因此把「构建产物身份」定为 P7 的第 0 切片，先于 SSR 协议基座。

三个关键取舍：

1. **未知值用占位串 `"dev"` 而非 `null`**——已核实 `.github/workflows/release.yml:106` 的 `assert.notEqual(info.build_time, 'dev')` 硬依赖此语义，且 `langs/cli/tests/version_contract.rs` 钉住同一形状。因此让站点/npm 侧跟随 Rust，而非反过来。
2. **时间恒为 UTC ISO-8601（`Z` 形式）**——git 的 `%cI` 输出带提交者本地时区偏移（实测 `2026-11-17T15:14:17+08:00`），同一 commit 换个时区构建就产出不同字符串，破坏可比性。改用 `%ct`（Unix 时间戳）换算。
3. **构建期戳使本地重复构建不再字节相同**——如实记为行为变化：可复现构建须显式设 `SOURCE_DATE_EPOCH`（已写成合同），发布管线注入 `ZIO_BUILD_TIME`（已有）。

## 交付

### 核心侧（主会话，e72a494）

- `langs/core/src/build.rs`（新）：`BuildInfo` 单一形状（`name/version/commit/ref/build_time/target/profile/dirty`）+ 编译期戳（`ZIO_BUILD_*` 注入，缺则 `dev` 占位）+ 纯函数 `epoch_to_iso8601`（Hinnant 算法，无日期库依赖，wasm-safe）+ 手写逃逸 JSON（与 `zio version --json` 同形状，含 `name` 字段）。
- `langs/core/src/bundle.rs`：`Bundle` 新增**可选** `build` 字段（`serde(default, skip_serializing_if)`）——没有戳的旧载荷照常解码运行，不是坏产物。
- `langs/core/src/wasm.rs`：导出 `build_info()`——浏览器侧从模块自身读身份，不问服务端。
- `langs/cli/src/build_info.rs`：下沉复用 core 形状（`zio version` 输出字节不变）+ `resolve_from_worktree`（管线戳优先，**只补缺项**；时间源 `ZIO_BUILD_TIME` > `SOURCE_DATE_EPOCH` > commit `%ct` > 墙钟）。
- `langs/cli/src/bundle.rs`：`zio build` 组装载荷时注入戳（工作树根由 `.git` 向上定位）。
- `tools/build-wasm.sh`：编译期注入戳（管线值优先，否则从 git 推导）。
- `.github/workflows/release.yml`：npm job 补 stamp 步骤 + wasm 构建注入 `ZIO_BUILD_*` + 生成并收入 `build-info.json`（此前发布的包会缺自身身份）。
- `.github/workflows/ci.yml`：npm-packages job 加身份合同测试。

### 站点与 npm 侧（agent 交付，a84a09d 合并，11 文件 +1029/−15）

- `apps/site/src/lib/build-info.mjs`（+175）：产出统一形状并保留 `tag/release/prerelease` 判定；`branch` 键改为 `ref`；未知值 `dev`；`dirty` 三态（dev/true/false）；四级时间来源；身份文件自身改写不算工作树脏。
- `apps/site/src/layouts/Base.astro`（+8/−2）：页脚显示版本／分支／commit／**构建时间**；占位字段整行不渲染；全部改用显式 `!== 'dev'` 判断（占位串是真值，真值判断会把它印给读者）。
- `apps/site/scripts/check-build-info.mjs`（新，212 行）+ `build-info.test.mjs`（146 行）：站点侧 6 项合同 + 单测。
- `contribs/node/zio-core/scripts/build-info.mjs`（新，227 行，自包含不依赖网络）+ `build-info.json`（提交进仓库，供 `files` 收录）+ `build-info.test.mjs`（205 行，含两侧逐字段对账）+ `package.json`（`files` 收录身份文件）。
- `apps/site/Dockerfile`：镜像构建上下文无 `.git`，提供 `ZIO_BUILD_TIME` build arg 作为稳定时间源。

## 当轮实跑（主会话独立复验，全部 exit 0）

| 门 | 结果 |
| --- | --- |
| `cargo test -p zio-core --test build_contract` | 8 passed：形状统一；未打戳的构建每个未知字段都是 `dev`（不伪造）；JSON 是 CLI 同形状且可解析；bundle 载荷携带戳往返存活；旧载荷（无戳）仍解码；epoch 换算与 `date -u -r`／Python 交叉验证 |
| `cargo test -p zio-cli --test bundle_contract` | 12 passed（新增 2）：真实 `zio build` 原生产物携带来源（版本等于 workspace、commit 是 hash 或占位、时间是 ISO-8601 或占位）；`SOURCE_DATE_EPOCH` 固定时两次构建的时间一致 |
| `cargo test -p zio-cli --test version_contract` | 3 passed（既有合同未破：`zio version` 输出字节不变） |
| `cargo test -p zio-core --test experiment_contract --test harness_contract --test zioge_contract --test image_contract` | 21 + 22 + 17 + 23 passed（回归无回退） |
| `cargo check -p zio-core --target wasm32-unknown-unknown --features wasm` | exit 0（`build_info()` 在 wasm 目标可编译） |
| `bun run check:build-info`（站点） | exit 0：10/10 单测 + 10 项合同 PASS，0 FAIL |
| `node contribs/node/zio-core/build-info.test.mjs`（npm） | exit 0：10/10 通过（含非法 commit 不伪造、脏判定三态、两次生成字节一致、提交者时区无关性、两侧对账） |
| `bun run build` | exit 0，427 页；产物页脚实测显示 `v0.6.0 · 开发版`、`分支：feat/zioge-live-exploration`、`commit a84a09dd`、`构建：2026-11-17T15:59:26Z`（Z 形式，无偏移） |
| 合并树全量门（83db0ef） | **exit 0，82 套件 / 1068 passed / 0 failed**（`RUST_MIN_STACK=134217728 cargo test --workspace --all-features --exclude zio-lang`，真实退出码入日志）。对账：1068 = 1049（P6 门）+ 8（build_contract）+ 2（bundle_contract 新增）+ 4（zio-cli bin 单测）+ 5（zio-core lib build 单测），精确吻合；82 = 81 + 1 新套件 |

## 实测抓到的真实缺陷

1. **时区漂移**：git `%cI` 产出 `2026-11-17T15:14:17+08:00`（提交者本地偏移），破坏 UTC `Z` 契约——改用 `%ct` 换算；两侧（Rust 与 JS）同时修正。
2. **epoch 常数写错**：`1764399000` 实为 `2025-11-29T06:50:00Z`（`date -u -r` 与 Python 双证），`1794900600` 才是 `2026-11-17T07:30:00Z`。实现本身经交叉验证无误，错的是测试期望串。

## 边界与挂账

- **bundle 载荷带戳后本地重复构建不再字节相同**——行为变化，非缺陷；可复现构建须显式设 `SOURCE_DATE_EPOCH`。
- **仓库内的 `build-info.json` 是构建快照**，不是"必须等于 HEAD"的声明；发布时由 `release.yml` 重新生成。
- **站点镜像构建上下文无 `.git`** → `commit/ref/dirty` 为 `dev`、`build_time` 落墙钟；Dockerfile 已提供 `ZIO_BUILD_TIME` build arg 作为稳定来源。
- **zioge 镜像本身不携带 build stamp**——镜像是内容而非构建产物，其不可变性由容器摘要与 runtime major.minor 兼容规则保证（ADR-045）。
- 既有挂账不变：PostgreSQL 真实例集成、钩子墙钟 timeout、P5-s2、issue #53、Linux OOM 注入实跑；P7A 前须闭合 MCP `seed_image` 受信镜像白名单。
