# zioge 战役 P0：合同冻结与基线记录

- 日期：2026-11-16。
- revision：zio 子仓库 `feat/zioge-live-exploration` @ `2913b43`（计划提交）+ 本记录同批的 P0 文档提交。
- 工作区限定：主 checkout `/Volumes/Data/Projects/zios/zio`；用户未提交修改（`apps/site/public/favicon.svg`、`apps/site/src/layouts/Base.astro`、`apps/site/public/brand/`）全程未触碰，核对行号以其当时工作区状态为准。
- 环境：macOS arm64（Apple M4）；rustc/cargo 1.99.1；bun（站点构建）；node 站点脚本。
- 性质：P0 是设计冻结工作包——交付核对证据、ADR 决定与预算登记；本轮未实现任何 runtime/站点行为，未运行任何 0.7 目标场景。

## 1. 交付物

| 交付物 | 位置 |
| --- | --- |
| 镜像格式／兼容 ADR | `docs/design/adrs.org` ADR-045 |
| I/O 与外部契约 ADR | `docs/design/adrs.org` ADR-046 |
| 文档统一 ADR | `docs/design/adrs.org` ADR-047 |
| 探索协议与站点边界 ADR | `docs/design/adrs.org` ADR-048 |
| zioge 设计合同 | `docs/design/zioge.org`（新） |
| 统一探索协议设计 | `docs/design/exploration.org`（新） |
| 文档约定更新（doc: 退役、DOC_FORMAT） | `docs/design/libdoc-convention.org` |
| 设计索引更新 | `docs/design/index.org` |
| 计划状态、§2 勘误、§10.4 预算、§14 冻结表 | `docs/plan/next-release-zioge-live-site.md` |

冻结来源：用户确认方向（计划 §1.1 的 11 项）保持原样；计划 §1.2 的 6 项实施建议经核对后转入 ADR（其中 §4.1「VM 编译函数待补齐」按实测修正——见 §3 勘误）。争议项均有唯一决定；后续工作包（P1–P10）的接口与负面验收以 ADR 与本文 §5 消费者清单为输入。

## 2. 本轮实测（基线证据，非验收）

全部命令实际执行，退出码 0：

1. **镜像 roundtrip**（291 节点代表镜像：2 roots、闭包共享状态、defpackage）：
   - `zio image save base2.zio -o base2.image --root c1 --root c2` → `saved base2.image (129197 bytes, 2 roots, 291 nodes)`，35ms。
   - `zio image run base2.image --eval '(list (funcall c1 1) (funcall c2 1))'` → `(17 102)`，34ms——保存前 `(funcall c1 0)`/`(bump c1 1)` 的副作用次序在恢复后如实延续，行为保真。
   - `zio image inspect` → `format: zio-image v1 / runtime: 0.6.0 / profile: still-v1` + 147+ required `native-binding` 能力清单。
2. **站点构建**：`bun run build`（apps/site）→ exit 0；402 HTML 页；dist 19MB（_astro 6.1MB）；首屏脚本 gzip ≈151KB；wasm 引擎 gzip ≈657KB（raw 1.97MB）。
3. 格式事实（CLI help 与产物字节）：现行 `zio image` 族＝save/inspect/run；`zio build --target native|browser|wasm-wasi`；镜像容器为裸 JSON 文本（无归档）。

适用边界：以上数字是 P0 冻结时点的基线测量（§10.4 预算表的「实测基线」列来源），不是 0.7 验收结果；未实现场景（SSR、实验会话、ZIP 按项读取）只登记预算，无基线。

## 3. 核对勘误（实现起点 vs 计划文本）

逐文件核对（image/bundle/io/pkg/transport/query_metadata/harness/cli/site/Docker/workflows）修正计划三处偏差，冻结按实际情况执行：

1. **VM 编译函数已可保存恢复**（计划 §4.1 说反）：编译闭包＝module artifact 引用＋捕获 cell。P1 真缺口＝宏恢复降级 AST（`compiled: None` 硬编码）、无名编译函数拒绝恢复、镜像无文档元数据。
2. **保存内容比计划表格宽**：一等 Package、类/实例/GF/方法、绑定 cell、env 函数槽（ADR-044）与导入台账、`root_names`（binding key，无权限语义；restore 按名绑定、第一 root 为入口）。
3. **两条授权通道并存**：CLI `--grant-dir`（GrantIoHost）vs harness CapabilitySet（CapabilityEnforcingIoHost，FileRead/FileWrite/Network/ProcessSpawn/JsEngine 五位）。ADR-046 冻结：CapabilitySet 为权威。
4. 其他冻结输入事实：`ImageLimits`＝1M 节点/2M 边/256MB/深度 256；restore 强制 runtime 版本逐字相等（新格式改为兼容规则）；`profile` 字段现行无校验（zioge 改 kind/target 显式声明）；Buffer＝JSON 数字数组（无二进制语义）；bundle payload＝`ZIOBNDL1` footer + JSON `EntrySpec{source,module,image}`；MCP 仅 stdio 8 工具；HTTP transport 无路由/无 TLS/无静态文件/Connection: close；`host/http-listen` 无任何 Zio 消费者；全仓无 llms.txt/robots.txt/sitemap；`zio image` 无 load 子命令。
5. 站点事实：402 静态页（无 SSR）；三条文档提取器并行（site JS `zio-lib-docs.mjs` / core `query_metadata.rs` / 运行时 `export-symbol-map.zio`）；`;; doc:` 631 处（langs 321／libs 301／tools 3／examples 6）；地图深链 hash `#node=`；`check-links.mjs` 指向已删除路由且无 CI 挂载；CI 不构建站点。

## 4. 消费者清单（迁移签收底账）

| 名称 | 消费文件数 | 运行时入口 |
| --- | --- | --- |
| 格式串 `zio-image` | 21（源码 5／测试 5／工具 1／文档 10） | wire.rs FORMAT 常量、harness run_image、MCP run 工具描述 |
| 扩展名 `.zio-image` | 18 | `zio build` 输入合同、`Session::run_image`、MCP `run.image_path` |
| `zioge` | 2（均为本计划文档；源码/测试/工具零出现） | 无——改名无既有实现包袱 |
| `;; doc:` 前缀 | 631 处（langs 321：core.zio 268 独占；libs 301；tools 3；examples 6） | query_metadata.rs、site zio-lib-docs.mjs（第二解析器）、export-symbol-map.zio（第三面） |
| 旧路由全集（P8 迁移矩阵输入） | `/`、intro+6 子页、tutorial/syntax/libraries/sicp-guide/cl-compat/contribute、`/map/`+36 主题页、`/reference/`（14 模块页+函数地图+325 符号页）、`/tools/`+3、`/download/`、`/playground/`、`/blocks/`、`/roadmap/`、`/agent/`；hash 深链 `#node=<id>` | [...slug].astro、map/index.astro、functions/[name].astro 等 |

## 5. 冻结决定一览

见计划 §14.1（plan 层冻结表）与 ADR-045～048（格式/I-O/文档/探索）。身份提供者、路由规则、支持矩阵、性能预算的完整决定以 §14.1 为准。

## 6. 未做与边界

- 未实现任何 zioge 行为（P1 起开始）；未运行数据库、浏览器、MCP 远程等 0.7 验收场景。
- 未触碰 0.6 发布状态（CHANGELOG 未发布节、tag、release-info 均未修改；仅新增设计条目见 CHANGELOG）。
- paca 未挂载，未更新在线任务状态。
- 用户未提交的品牌资产修改（favicon/Base.astro/brand/）未纳入本批提交。
