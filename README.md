# Zio

> 以完备、高性能与可扩展为设计目标的通用 Lisp。

Zio 以 S-expression、代码即数据、词法闭包和宏组织程序；以 ZOS 的多分派、方法组合和元对象协议支持开放扩展；以自描述、自举和双向互操作连接人、Agent 与不同宿主。语言语义独立于 Rust、某个执行后端或应用。

这段定位说明语言的设计方向，不代表任一发行版已经具备全部目标。**语言定义看 `docs/`，实现基线与验收记录在 `docs/plan/`。**

## 安装

从 GitHub Releases 安装预编译二进制（自动校验 SHA-256）：

**macOS / Linux：**

```sh
curl -fsSL https://raw.githubusercontent.com/use-zio/zio/main/tools/install.sh -o install-zio.sh
sh install-zio.sh
# 指定版本或组件（zio / zio-lsp / zio-mcp）：
# sh install-zio.sh --version 0.1.0-rc.3 --component zio
```

**Windows (PowerShell)：**

```powershell
Invoke-WebRequest -Uri https://raw.githubusercontent.com/use-zio/zio/main/tools/install.ps1 -OutFile install-zio.ps1
.\install-zio.ps1 -AddToPath
# 指定版本或组件：
# .\install-zio.ps1 -Version 0.1.0-rc.3 -Component zio -AddToPath
```

安装完成后，按提示加载 `zio-env.sh`（或 `zio-env.ps1`）即可使用 `zio`。

## 从一个程序开始

```lisp
(println "Hello, Zio!")
(defun square (x) (* x x))
(println (square 7))
```

输出：

```text
Hello, Zio!
49
```

已安装的 CLI：

```sh
zio hello.zio
zio                 # 交互会话
```

从源码运行：

```sh
cargo run -p zio-lang -- hello.zio
```

安装渠道、版本、平台与发行边界见[发行说明](docs/plan/release.md)；发行归档统一命名为 `<component>-<version>-<target>.<ext>`（校验文件为 `<archive>.sha256`），不从语言设计目标推导安装包能力。

## 阅读路径

| 目录 | 回答的问题 | 入口 |
| --- | --- | --- |
| [`docs/design/`](docs/design/index.org) | 语言是什么，遵守什么合同，为什么作出这些架构决定？ | [语言地图](docs/design/language-map.org) · [架构](docs/design/zio-architecture.org) · [ADRs](docs/design/adrs.org) · [设计动机与取舍](docs/design/language-rationale.org) |
| [`docs/book/`](docs/book/index.org) | 怎样读写 Zio 程序？ | [语法速查](docs/book/syntax-reference.org) · [详细语言参考](docs/book/language-reference.org) |
| [`docs/plan/`](docs/plan/README.md) | 实现在哪里，接下来做什么，如何验证？ | [路线图](docs/plan/roadmap.md) · [当前里程碑](docs/plan/current.md) · [特性矩阵](docs/plan/feature-matrix.md) · [基准方案](docs/plan/benchmarks.md) |

设计与决策不维护完成率、测试数或发布进度；这些只在 `docs/plan/` 中记录。旧规格、实现教程和验收记录已随 docs/plan 瘦身移出仓库（全文在 git 历史，`5f84d33` 及之前），不能作为当前规范或本轮验收。`docs/` 语料是仓库内部内容，站点只发布产品面（入门、语法、参考与下载）。

## 组成与边界

- `langs/`：核心语言运行时、求值器、自举前端、GC、模块加载与字节码/镜像容器（`zio-core`）。
- `toolchain/`：CLI 启动器（`zio`）、LSP（`zio-lsp`）、MCP 执行服务（`zio-mcp`）、包管理与打包工具链。
- `libs/`：内置库——`std`（集合/datalog/io/http/proc/test/pipeline 等标准库）、`numa`（数值/向量/张量）、`rill`（CLI 解析）、`interop`（JS 互操作包装）、`zdb`（嵌入式数据库）；只收领域中立词汇，领域包归各自仓库。完整归属见[仓库结构与模块归属](docs/design/repository-structure.org)。
- `contribs/`：可信宿主、外部引擎、传输、绑定与适配——`native/{host,js,py,proc,c-embed}`、`python`、`tensor`、`platforms/esp32`（平台目标探测）、`editors`、`tree-sitter-zio`、npm 打包适配（`contribs/node/`）与发行打包适配（`contribs/packaging/`：Homebrew、Guix、pacman、nfpm、Docker）。完整清单见[仓库结构与模块归属](docs/design/repository-structure.org)。
- `apps/`：文档站点（`site/`）与包注册表服务（`registry/`）。

GC、数值、IO、Trace 等机制通过明确合同组合；Zio 自身承担越来越多的前端、库和策略。模块化不要求活动堆热切换 GC，也不要求全部值装箱或全部机制用同一种实现语言。

GROIZ、LOOM 等消费者持有自己的业务，不反向定义语言语义（agent 编排栈于 2026-11-09 分离至 [use-zio/loom](https://github.com/use-zio/loom)，groiz 模式）。标准库和官方扩展的实现及交付范围见[实现能力矩阵](docs/plan/feature-matrix.md)。

## 参与开发

先读 [`AGENTS.md`](AGENTS.md)，再从 [`docs/plan/README.md`](docs/plan/README.md) 和[当前里程碑](docs/plan/current.md)选择有明确前置与验收的切片。语言行为变更先更新设计和 ADR，再更新手册、实现与验收证据；文档迁移必须同步导航、站点和发行资源路径。

## 许可证

MIT（见 workspace 的 `Cargo.toml` 许可证声明）。
