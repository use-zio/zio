# I02 规格：byte 与文本 IO 协议（宿主层首批切片）

日期：2026-11-03。状态：**Proposal / I02 工作包规格草案；其中"首批切片"一节描述本 checkout 已实现的宿主层合同（见 §4 验收记录），语言绑定仍为提案、未采纳**。

关联：[I01 能力组合规格](2026-11-03-i01-capability-composition.md) · [IO 评审](2026-11-02-composable-io-review.md) §4 · [路线图](../../ecosystem-roadmap.md) I02 行。

## 1. 决定（本规格固定的协议语义）

单位是**字节**；文本是字节之上的 UTF-8 适配层。首批协议落在宿主层（`IoHost` 的 Rust 接口），Zio 源码可见的绑定（如 `read-bytes`/`with-open`）另行采纳后接线。

| 边界 | 决定 |
| --- | --- |
| 部分读取 | `read_bytes(path, offset, buf) -> usize`：返回实际读到的字节数；0 只在"offset 超过文件长度"时出现，与其他结果可区分。调用者循环组装，同一语料对 Native 与 Memory 生效 |
| EOF／空请求 | 空文件读到 0 字节；`offset == len` 返回 0（正常结束）；`offset > len` 返回 0；两者不区分"空文件"与"读完"——调用者用长度或第一次偏移判断，不引入伪造的 EOF 对象 |
| 部分写入 | `write_bytes(path, offset, bytes) -> usize`：返回实际写入数；写入超过当前长度时 Memory 直接扩展，Native 由文件系统语义决定（首个切片遵循宿主）；错误返回已写入数不丢失 |
| 拒绝路径 | 能力缺失 → `capability-denied`（I01）；路径越界/不存在 → 具名 IO 错误，与文本 `read_file` 同类别 |
| UTF-8 适配 | 解码器跨块累积：不完整的多字节序列留在缓冲，绝不提前解码；非法序列与 EOF 截断是**具名错误**，不用替换字符静默吞掉；BOM 与换行政策首批不改写（原样字节透传，文本层按 UTF-8 解码） |
| flush／close | 首批文件端点无句柄：每次调用直接落盘（Native）或直接改内存表（Memory），因此没有用户缓冲需要 flush，也没有 close/half-close——这些留给句柄型 Port（后续切片，接口不在本批冻结） |
| Buffer | 首批用调用者提供的 `&mut [u8]`；别名/借用生存期问题由 Rust 借用检查承担，不进入语言合同 |
| 并发 | 文件端点无句柄，并发语义归结到底层存储：Memory 表由锁串行化，Native 遵循文件系统；语言级并发保证待 A01 |

**明确不做（首批排除）**：句柄型 Port、双工半关闭、用户缓冲 flush、fsync 承诺、零拷贝、非阻塞。现有九个文本方法不改语义、不移除（迁移所有调用者之前不动旧接口——本批是纯增量）。

## 2. 公开签名（宿主层 Rust 接口，已按此实现）

```rust
// 独立 trait，而非 IoHost 的默认方法：不能提供字节访问的宿主直接不实现，
// 包装器因此不可能"意外继承一个拒绝默认却本想透传"。需要 IoHost 超trait。
pub trait ByteFileHost: IoHost {
    fn read_bytes(&self, path: &str, offset: u64, buf: &mut [u8]) -> Result<usize, EvalError>;
    fn write_bytes(&self, path: &str, offset: u64, bytes: &[u8]) -> Result<usize, EvalError>;
    fn file_length(&self, path: &str) -> Result<u64, EvalError>;
}
```

- `StdIoHost`：真实文件实现（seek 循环；错误保留 `std::io::Error` 文本）。**0 字节写入也先 open/create**——空写是"创建目标"的文档化方式。
- `BufferIoHost`：虚拟文件表从 `HashMap<String, String>` 升级为 `HashMap<String, Vec<u8>>`（文本 API 仍是 String 视图，按 UTF-8 边界检查转换——存非 UTF-8 字节时文本方法报具名 `non-UTF-8` 错误，不静默替换）；过去末尾的写入按 pwrite 语义零填。
- `CapabilityEnforcingIoHost`：新增 `with_byte_host(Arc<dyn ByteFileHost>)` 注入受门控的字节后端；`read_bytes`/`file_length` 由 FileRead 门控，`write_bytes` 由 FileWrite 门控（与文本方法同位）。能力通过但未注入后端时报 `host does not grant byte-level file access`——I01 §2.7 的"位有、支撑无"分层。
- UTF-8 适配器：`Utf8Accumulator`（core），`feed(&[u8]) -> Result<String, EvalError>` 返回本次完整可解码文本（不完整尾巴留缓冲），`finish()` 对 EOF 截断报错。
- 能力拒绝文案实测为 `capability denied: FileRead`（空格）；代码库中另有手写 `capability-denied:` 前缀（如进程隔离消息），统一拼写列入 I01 后续决定。

## 3. 语料（Native 与 Memory 同一份）

| # | 场景 | 预期 |
| --- | --- | --- |
| 1 | 全量读（小于缓冲） | 字节相等 |
| 2 | 强制每次只读 3 字节循环 | 组装结果与原文件逐字节相等 |
| 3 | offset=len / offset>len | 0 字节，无错误 |
| 4 | 空文件 | 读 0 字节；file_length=0 |
| 5 | 短写循环（每次只写 2 字节） | 组装结果逐字节相等，无丢失无重复 |
| 6 | 中间偏移写（覆盖 + 扩展） | 覆盖区更新，原字节保留 |
| 7 | UTF-8 四字节字符拆两次读 | 只解码一次，文本与原串相等 |
| 8 | 非法 UTF-8 序列 | 具名错误（invalid utf-8），非替换字符 |
| 9 | EOF 截断的多字节尾巴 | finish() 具名错误 |
| 10 | 无 FileRead 能力读字节 | capability-denied: FileRead |
| 11 | 文本方法读非 UTF-8 字节文件 | 具名错误，不改写内容 |

## 4. 验收记录（本批切片，2026-11-03，macOS arm64，dev profile）

- 实现：`langs/core/src/io.rs`（`ByteFileHost` trait、StdIoHost 真实实现、BufferIoHost 字节存储 + 文本 UTF-8 边界、`Utf8Accumulator`）、`langs/core/src/harness.rs`（`with_byte_host` 能力门控注入）。
- 新合同：`langs/core/tests/io_contract.rs` 4 项测试覆盖 §3 的 11 项场景——`StdIoHost`（真实临时文件，绝对路径）与 `BufferIoHost`（虚拟表）**同一份参数化语料**运行，两后端结果逐字节相等；`cargo test -p zio-core --test io_contract` → 4 passed。
- 语言绑定（`read-bytes` 等 Zio 源码入口）**未实现**——等本规格采纳后与 I01 组合规则一起接线；当前 Zio 源码不可见此能力，无假运行入口。

## 5. 后续切片顺序

1. 语言绑定采纳：`read-bytes`/`write-bytes`/`file-length` 内建 + reference 更新（破坏面：无，纯新增）。
2. 句柄型 Port（open/close/部分读写/flush 政策）——需独立规格，冻结前不实现。
3. WASM/WASI profile 的 byte 端点与明确缺能力拒绝。
4. 性能场景（Memory reader/writer、文件顺序与批量读写）按路线图记录工作负载与重复次数，未测不填数。
