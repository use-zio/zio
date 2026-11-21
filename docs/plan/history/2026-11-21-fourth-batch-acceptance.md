# 第四批验收记录：ZOS 对象与行为／构建与发行（语言战役第四片）

- 日期：2026-11-21
- 章节：逐章计划第四批两行（ZOS 对象与行为、构建与发行）；批次约定「第四批验证两种演化。ZOS 面向正在运行的对象与方法重定义，发行面向不同版本的制品和运行器。官网以两个真实发行验收版本切换、规则查询、兼容执行与已有会话的版本固定」
- 源码修订：main @ 79b5af7（zio 仓，第三批 PR #72 合并后）之上的分支头
- 工作区限定：zio 主仓独立分支工作树；apps/server/selfcheck.mjs 与 tools/build-site-zioge.sh 的 P7-c 未提交改动全程未混入（本批构建双发行用同一 CLI 命令行直接执行，未调用该脚本）
- OS／CPU：macOS 26.6.2／Apple Silicon（arm64）
- 构建模式：debug（CLI 实跑＋合同测试）；性能断言未做（release 单独口径）
- 运行 profile：VM 权威面（Session.eval）、真实 CLI（image save/inspect/pkg）、stage-0 元循环（interpreter intrinsics）、apps/server 交付物启动（真实 HTTP + P6-b runner 子进程）
- 依赖规则：ADR-006/013（ZOS 分派与缓存一致性）、ADR-021（VM 权威面）、ADR-031（堆策略）、ADR-045/046（zioge 合同）、ADR-049（构建产物身份）、zos-spec.org（已定/待裁决边界）

## 〇、四处实现缺陷（实测逼出，最小复现→修复→回归）

第四批开局探针与合同逼出四处「规范已定、实现未兑现」的缺陷；ZOS 三处、构建发行一处。

### 1. C3 不一致继承图不拒绝（zos-spec「类、继承与槽」）

**复现**：`(defclass A (X Y))`＋`(defclass B (Y X))`＋`(defclass D (A B))`——C3 merge 死锁时旧实现「just return what we have」静默返回部分结果，D 定义成功、cpl=[D,A,B]。环形的更隐蔽形状（P 继承占位 Q、Q 继承 P）甚至「合并成功」但 cpl 重复出现 Q。规范原文：「不一致继承图必须拒绝，不能依靠注册或哈希遍历次序选取父类」。

**修复**（zos/class.rs）：`c3_linearize` 返回 Result——merge 死锁报「inconsistent class hierarchy for D: no linearization orders X, Y consistently」；结果含重复类名报「…appears more than once…（cyclic superclass chain）」。defclass 与 stage-0 interpreter 的 `:class` intrinsic 两处接线为类型化定义错误（带 span）。

### 2. primary 链的 call-next-method 缺失（zos-spec「标准方法组合」）

**复现**：`((x Dog) (call-next-method))` → `symbol not found: *next-method*`——规范：「默认只进入最具体 primary；其他 primary 不会自动逐一执行，通过 call-next-method 显式进入较不具体 primary」「call-next-method 在标准组合的 around 与 primary 中有定义……primary 的 next 是下一个 primary」。实现只在 around 链绑定 next。

**修复**（zos/apply.rs）：primary 链自最一般向最具体逐层包装，每个 primary 的调用环境绑定 `*next-method*` 指向链的余下部分（与 around 包装同一机制，编译面 `[:global "*next-method*"]` 经 env 链解析）；:before/:after 只在整链外跑一次（next 调用不重跑它们，规范「before/after 不是资源清理机制」同步钉住）；最一般 primary 的 next 是显式终结器——报「no next method available: the most general primary of g was already called」，不泄漏外层词法链上的旧绑定。伴随一个口径兑现：只有 around/before/after 可用（无 primary）时从静默 nil 改为结构化诊断「no primary method for …」——规范将「无 primary」与「无适用方法」「next 耗尽」并列为应产生可定位诊断的情形。

### 3. 分派缓存键泄漏重定义（zos-spec「泛型函数」×ADR-013）

**复现**：defclass A（无超类）；defmethod g on Base；`inst-old = (make-instance 'A)`；重定义 A 继承 Base；`inst-new = (make-instance 'A)`；先 `(g inst-new)` 再 `(g inst-old)`——旧二进制两调用都返回 `:base-only`：缓存键只含类名 hash，新实例分派把适用方法列表缓存进这个键，旧实例命中同一键、执行了特化符不适用于它的方法。ADR-013：「所有影响适用方法的参数、类与方法变化都要进入有效性判断」；zos-spec：「不能让方法注册顺序、缓存命中与否决定结果」。

**修复**（zos/gf.rs）：分派语义（适用性 is_subclass_of_name ⟺ 特化名 ∈ cpl、排序 spec_pos_in_cpl）是实参优先级表内容的纯函数——缓存键改为逐实参对整个 CPL 折叠派生。重定义产生新 CPL 即新键（旧实例持旧类对象=旧键），不需要显式失效钩子；占位类（内置值分派）CPL 恒定，缓存照常命中。修复后：新实例 `:base-only` 正确、旧实例 `no applicable method for g with args ["A"]` 正确。

### 4. 跨进程镜像产物不可复现（构建与发行章「比较产物摘要」实验）

**复现**：同一源码在两个独立进程（独立目录+独立 HOME）各跑 `zio image save`——字节摘要**不同**。同进程内两 encode 相等早已钉住（image_contract encoding_is_deterministic），泄漏源在跨进程：环境绑定的编码循环按 `owned_bindings()`（无序 HashMap）迭代，循环顺序决定节点编号分配，RandomState 每进程种子不同→节点序漂移→字节不同。实例槽编码同理。

**修复**（image/mod.rs）：env 绑定与实例槽编码改为按名排序（fns 槽与 Package interned/exports 原本就有同纪律）。修复后三目录独立重建字节一致。

## 一、ZOS 章——两类组合实验与未定规则对照

`zos_contract`（10 测试，VM 权威面）。辨别实验两问：改变两个实参的类组合采集真实方法次序；比较类重定义前后旧实例和新实例可见的槽及方法。

### 实验一：两实参类组合 × 方法次序

| 组合 | primary 实测 | 次序实测 |
| --- | --- | --- |
| (Circle, Solid) | :circle-solid | before 最具体先行、after 最不具体先行 |
| (Circle, Fill) | :circle-fill | 全组合 5 事件精确序 |
| (Shape, Solid) | :shape-solid | |
| (Shape, Fill) | :shape-fill | 实参组合一变，可见方法集整体收缩（Circle 方法全部不适用） |
| (Solid, Circle) | **no applicable method** | 分派考虑全部参与特化的参数，不是只看第一个 |

primary 链：Puppy→Dog→Animal 三级经 call-next-method 穿透，结果组合 "puppy-dog-animal"；无 next 调用时较不具体 primary **不自动执行**（日志只现 :dog-primary）；最一般 primary 调 next 报耗尽。around：最具体者包住全部（enter/exit 逆序配对），可不经主体直接返回（primary 未跑）。

### 实验二：类重定义的版本边界（现状钉）

重定义 Widget：无超类+槽 pos → 继承 Base+槽 label。

| 观测 | 旧实例 | 新实例 |
| --- | --- | --- |
| tag（方法在 Base） | **no applicable method**（旧链无 Base） | :on-base |
| slot-value :pos | 1（旧槽完好） | slot not found |
| slot-value :label | slot not found | "l" |
| class-precedence-list | [Widget] | [Widget, Base] |
| class-slots | [pos] | [label] |

旧实例持有出生时的类对象——旧优先级表、旧槽、旧可见方法集；新实例用新定义。**缓存有效性**（ADR-013）：重定义后无需任何方法注册，新实例分派即得新链结果，旧实例分派即得旧链拒绝；两个填充顺序（先新后旧/先旧后新）都正确。

### 未定规则（对照提案，立案待裁决）

zos-spec:105-107 待裁决清单中本批实验触碰到的三项：

1. **歧义报告形式**：两方法特化符全同（逐参数 CPL 位置相等）时无法排序。本批按规范底线「不能让方法注册顺序决定结果」实现为**类型化拒绝**（"ambiguous applicable methods … cannot be ordered without registration sequence"，primary 与 around 组内扫描；before/after 组等价方法同样拒绝）。CLOS 惯例同形（等价方法=program error）；替代方案=按注册序允许（现状旧行为）或按定义序 canon。待裁决后若改口径，改 `zos/gf.rs` dispatch 的歧义扫描即可。
2. **类重定义迁移协议**：急切/惰性迁移、原子范围、在途版本固定全部未实现——现状=绑定覆盖+旧实例持旧类（本批钉住的版本边界）。提案方向：(a) 惰性 per-instance 迁移（访问时按 update 协议升级）；(b) 急切全量迁移+失败回滚；(c) 文档化「重定义不迁移，旧实例按旧修订工作」并把迁移交给显式 API。缺口：GF 分派缓存已随 CPL 键自然隔离，但**修订身份不可查询**（无 class-revision/instance-revision 反射）。
3. **槽协议五态**：不存在/未绑定/nil/只读/被拒——现状只有「不存在」（slot-value 报错）与「nil」两态；无槽写入操作、initform 不解析（恒 None）、initarg 覆盖次序未定。make-instance 的 initarg 填充与缺槽拒绝按现状钉住。

另有规范明确不重开的方向确认：多分派、标准组合四类限定符、call-next-method 语义、C3 默认——本批全部按规范兑现并钉住。AMOP 入口（compute-applicable-methods 等）与自定义方法组合未实现，属同一待裁决清单（名称/参数/可重入性需统一裁决），不在本批范围。

## 二、构建与发行章——三个实验

`build_release_contract`（2 测试，langs/cli，真实 CLI 二进制+库面）。

### 实验一：独立目录重建，比较锁定依赖和产物摘要

同一 RELEASE_SOURCE（共享单元格+闭包的图形状）在两个独立沙箱（独立目录+独立 ZIO_HOME）各跑 `zio image save --kind env`：字节 sha256 相等、`zio image inspect` 清单输出逐行相等（runtime/snapshot sha/contents）；第三个沙箱复跑同一摘要。锁文件重装逐字节一致由 package_manager_contract 的 reinstall_from_lockfile_is_byte_identical 承载（本记录引用不重复）。**开局对拍抓到跨进程不可复现缺陷**（见〇.4），按名排序修复后重建一致——这正是「比较产物摘要」实验要暴露的东西。

### 实验二：兼容与不兼容运行器检查恢复结果

运行器兼容规则=same major.minor（runtime_compatible）。端到端形状：

- **兼容运行器**（patch 0.6.0→0.6.999 的重打包容器）：开箱通过、**完整恢复**——恢复后调进镜像里的闭包，共享单元格计数 40+2=42 正确；`zio image inspect` 零执行门照常打印清单。
- **不兼容运行器**（minor 0.6.0→0.7.0）：开箱即类型化拒绝「runtime compatibility mismatch: image requires 0.7.0, this is 0.6.0」——拒绝发生在读图之前；CLI `image inspect` 同样拒绝（真进程、fail-closed）。
- 开箱的第二道门也实测确认：图头与清单的 runtime 必须一致（"graph runtime … disagrees with manifest …"）——单改清单的重打包会被它抓住，因此运行器手术必须成对改写图头并刷新快照摘要（合同的重打包助手即按此构造，从反面钉住这道门的存在）。

### 实验三：同一站点加载两个真实发行（批次四项）

apps/server 交付物启动（真实 HTTP，P6-b runner 子进程），全部产物为真实构建：

1. **两个发行容器**：同一 main.zio（当前源码）+ 两个真实时点的内容图（git 历史 e34ac1b 的 concepts-graph.json 100852 字节 / HEAD 113285 字节，sha256 e8997c11… / 99c579cf…）各构建一份 app 镜像——site-v1.zioge（68452 字节）、site-v2.zioge（70535 字节），构建命令与 build-site-zioge.sh 同管线（直接 CLI 执行，未动他人未提交的脚本）。
2. **同一站点**：v2 容器作主实例启动（`zio --app site-v2.zioge --app-bind 127.0.0.1:8123 --app-root <dir>`，启动日志 `mounts:"main,v1"`）；v1 发行容器资源区**原字节**（unzip 原样取出，摘要=v1 容器校验值）作附加挂载 v1（mounts.json+ACTIVE）。
3. **版本切换**：概念列表页摘要头三连——main 99c579…→ACTIVE=v1 后 e8997c1…→回切 main 99c579…（同进程、缓存分区不串）。
4. **规则查询**：两发行下概念页（`/v/v2/zh/concepts/values-and-expressions`、`/v/v1/zh/concepts/values-and-expressions`）各 200，标题、实验关联正文按激活发行渲染，摘要头各自正确。
5. **兼容执行**：两发行下各显式创建实验会话（closure-sharing-isolation）并经真实 runner 跑步骤 1——输出 ["1","2","2"]、fuel 21798、错误无（两发行实验基线语义一致，内容图层的差异在概念/边层）。
6. **已有会话版本固定**：ACTIVE 切 v1 后重放 main 下创建的旧会话——应答摘要仍 99c579…（钉定值，不查当前激活）、观察与首跑一致；v1 下显式创建的新会话绑定 e8997c1…（切换后显式创建才升级）。

发行记录（language-standard.org:156-176 的 release record——关联制品、运行器身份、兼容要求的目录层）**无实现**：CLI 只有 pkg/image/build/self-build 命令族；清单四项独立兼容检查中 =:features= 与 =:target= 只解析不检查（zioge.org:47 与 ADR-045 决定 5 要求四项分开检查）；save 侧 features/target/provenance 无 CLI 旗标可写。三项如实挂账立案；容器级（runtime/wasm/引擎摘要配对）切换归部署片（P7-d 边界 1 的既定边界，本批验收的是内容层双发行+容器交付物的组合形态）。

## 合同与文档清单

- `zos_contract`（10 测试，langs/core）：两实参组合次序矩阵、before/after 次序随组合变化、primary 链与耗尽、around 包裹/跳过、C3 拒绝（死锁+环+菱形对照）、歧义拒绝（primary/around 两组）、重定义版本边界（方法/槽/CPL 元数据四维）、缓存有效性（ADR-013）
- `build_release_contract`（2 测试，langs/cli）：独立目录重建字节一致、兼容运行器完整恢复+不兼容类型化拒绝（库面+CLI 端到端）
- 修复文件：langs/core/src/zos/class.rs（C3 拒绝）、zos/apply.rs（primary 链+无 primary 诊断）、zos/gf.rs（CPL 缓存键+歧义扫描）、zos_forms.rs 与 interpreter.rs（defclass 错误接线）、image/mod.rs（编码按名排序）
- language-design-review 第 12/14 章补实测取证段

## wasm 探针清单（重建包，node fed-Buffer 法，7/7 全过）

两实参组合次序矩阵、primary 链三级穿透、重定义版本边界（旧实例按旧链拒绝/新实例新链）、C3 定义期拒绝、等价方法歧义拒绝、letfn 互递归锚点、跨宽键锚点——ZOS 四处修复在 wasm 面全部生效（ZOS 无条件编译，无 cfg 排除）。

## 立案 issue（本轮验收产物）

- ZOS 待裁决三项落地取舍：歧义报告形式、类重定义迁移协议（含修订身份反射）、槽协议五态与 initform（zos-spec:105-107 清单的本批触碰面）
- 清单兼容检查缺口：zioge manifest 的 :features/:target 只解析不检查、save 无 provenance/features/target CLI 旗标（zioge.org:47、ADR-045 决定 5）
- 发行记录体系未实现（language-standard.org:156-176、design-review 第 14 章的 release record/catalog 层）

## 测量边界

- ZOS 语义断言在 VM 权威面；stage-0 元循环面走同一 zos::apply 分派（interpreter `:class`/`:method` intrinsics 接线同修复），meta_interpreter_contract 既有组合次序测试继续承载元循环面；AST 面 defclass 为特殊形式直接求值，无独立断言
- 歧义扫描在每组分派结果上执行（每调用一次），未做缓存——歧义是错误路径，命中即拒绝；性能断言归 release 口径
- 独立目录重建的字节一致以 debug 构建验证；release/跨平台产物的复现由 release.yml 管线（SOURCE_DATE_EPOCH+打戳）与 bundle_contract 承载，本记录不重复
- 双发行实验的时点内容图取自 git 历史（e34ac1b/HEAD），发行差异=内容图层；实验基线与服务器逻辑两发行相同（P7-d 边界 1 的挂载集口径）
- 全仓门结果见下节

## 全新全仓门（防陈旧二进制口径）

`RUST_MIN_STACK=134217728 cargo test --workspace --exclude zio-lang --no-fail-fast`（本批全部改动落盘、wasm 重建后全新起跑）：**94 套件 / 1186 测试全绿，0 失败**，exit 0。

- 对账：第三批门 92 套件/1172 → 本批 **+2 套件**（zos_contract、build_release_contract）**+14 测试**（两新合同 12 + zos/class.rs 内联单测 2：不一致次序拒绝、环链拒绝）——数目闭合，无隐藏改动面
- self_hosting 含于 zio-core 面（本会话单独回归实测 4/4，2832s≈47min，全仓门内同二进制重跑）；exclude zio-lang = 预存在 pyo3 缺口，与本批无关
