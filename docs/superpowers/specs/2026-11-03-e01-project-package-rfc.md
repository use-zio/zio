# E01 / EKO-006 RFC：项目模型与包闭环（路径与 git 优先，registry 不在首批）

日期：2026-11-03。状态：**已采纳并实现（`zio project init/resolve/verify` + 装配期根注入，合同 4/4）；registry/语义版本区间维持首批排除**。现状：`require` 解决模块加载（ModuleRoots 授权 + 注册表缓存），**不是包管理**——无版本、无锁文件、无独立安装。

关联：[路线图](../../ecosystem-roadmap.md) E01/EKO-006 行 · [M02 恢复授权](../../feature-matrix.md)（grant 模型复用）· [I02 协议](2026-11-03-i02-byte-text-protocol.md)（锁文件的字节哈希用 ByteFileHost 读）。

## 1. 推荐模型

### 1.1 项目清单（manifest）

推荐 `zio-project.zio`——**Zio 数据字面量**，不用新格式解析器：

```zio
{:name "acme/tools"
 :version "0.3.1"
 :language ">=0.2"
 :dependencies
   {:acme/persist {:path "../persist"}                      ; 路径包
    :acme/http    {:git "https://github.com/acme/http"
                   :rev "1a2b3c4" :checksum "sha256:…"}}}   ; 固定 revision
```

理由：读它只需要现有 reader；schema 校验用现有运行时；不引入 TOML/JSON 双格式。清单是**声明**，不含可执行代码（读取时不 eval 任意表达式，字段校验拒绝多余键）。

### 1.2 锁文件

`zio-lock.zio`——解析产物，只读：每个依赖的解析来源（路径的 canonical 绝对路径、git 的 rev + 内容哈希）、传递依赖闭包、解析时间。**内容摘要 ≠ 包名**：路径包哈希其全部 `.zio` 源文件（排序 + sha256），git 包哈希 rev 的树。锁文件进入版本控制；离线复建以它为准。

### 1.3 解析与离线

- 路径依赖：canonical 后直接用（开发闭环）；哈希进锁文件保证"离开 checkout 可复现"可校验。
- git 依赖：固定 rev clone 到**离线缓存**（`$ZIO_CACHE/deps/<name>/<rev>`，默认 `~/.cache/zio`）；离线时缓存命中即用，未命中按名报错。
- 传递依赖冲突：同名不同版本 → 解析错误（首批不做版本联合/多版本共存）。

### 1.4 与 require 的边界

包解析产物是**模块根列表**——装配时与 `--lib-dir` 同一路径进入 `ModuleRoots`（授权模型不变，I01 §2.7 分层）。`require` 语义零改动；包管理是**装配期**机制。清单声明的能力需求（未来字段）只能收窄宿主授权，不能扩大（I01 §2.6）。

## 2. CLI 面（候选，采纳后实现）

```sh
zio project init          # 写最小清单
zio project resolve       # 解析 + 写锁文件（离线时只验证）
zio project verify        # 按锁文件校验内容哈希，不改缓存
```

`zio run/build/test` 读取当前目录清单并预装配模块根。现有脚本路径（无清单）行为完全不变。

## 3. 验收（E01 退出条件，对应路线图）

1. 两个独立项目消费同一个路径包：各自解析、锁文件哈希一致；改动包源码后哈希变化可被 `verify` 发现。
2. git 固定 rev + 内容校验：断网后从缓存复建成功；缓存缺失时按名报错。
3. 冲突：同名依赖两个不兼容版本 → 解析失败并点名两条来源。
4. 无清单的目录：现有 `require` 行为逐字节不变（回归语料）。
5. 性能：resolve 对 50 依赖闭包 < 1 s（native，dev profile 记录，不作发布承诺）。

## 4. 明确不做（首批排除）

公共 registry、语义化版本区间解析（先固定 rev/路径）、构建脚本执行（manifest 无代码）、多版本共存、跨语言包。D15 的"包扩展名/registry 协议"留给独立决策，本文不绑定。
