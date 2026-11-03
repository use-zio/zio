# Port 规格：句柄型字节端点（I02 §5.2 / I03 首批资源）

日期：2026-11-03。状态：**已采纳实现（同步宿主层首批）；异步/并发政策留待 A01**。

关联：[I02 协议](2026-11-03-i02-byte-text-protocol.md) · [I03 Scope 规格](2026-11-03-i03-scope-with-open.md)。

## 1. 语义（本规格冻结）

Port 是**有游标的字节端点**，与无句柄的 `read-bytes`/`write-bytes` 并存：游标前进由读写驱动，不再由每次调用传 offset。

| 操作 | 签名 | 语义 |
| --- | --- | --- |
| 打开读 | `(port-open-read path)` → Port | 需 FileRead；文件须存在；游标 0 |
| 打开写 | `(port-open-write path)` → Port | 需 FileWrite；不存在则创建，存在则**截断**；游标 0 |
| 打开追加 | `(port-open-append path)` → Port | 需 FileWrite；游标 = 文件长度；写总是追加 |
| 读 | `(port-read p len)` → Buffer | 最多 len 字节，游标前进实际字节数；len=0 → 空 Buffer；到达 EOF → 空 Buffer（与 read-bytes 的 offset 语义一致） |
| 写 | `(port-write p buf)` → Integer | 写全部字节，游标前进；返回计数（首批总是 buf 长度，宿主拒绝时错误） |
| 游标 | `(port-position p)` → Integer | 当前字节偏移 |
| 关闭 | `(port-close p)` → :closed/:already-closed | 幂等；释放底层，后续操作按名拒绝 |
| 查询 | `(port-closed? p)` → bool | |

拒绝路径：能力缺失 → `capability denied: FileRead/FileWrite`；无 Port 底层（浏览器 WASM、未注入宿主）→ `port-open-*: host does not grant byte-level file access`；关闭后操作 → `port operation on closed port`；打不开的路径 → 具名 IO 错误。

**首批排除**：双工、半关闭、flush 政策（首批写直达）、跨线程共享 Port（Port 是普通值但 !Send；跨 Task 传输按 A01 可传输子集拒绝）。

## 2. Scope 集成

Port 打开即受 [`with-open`](2026-11-03-i03-scope-with-open.md) 管理：

```zio
(with-open [p (port-open-read "data.bin")]
  (buffer->string (port-read p 1024)))   ;; 块退出自动 port-close
```

with-open 的 finalizer 对 Port 是 `port-close`；重复关闭幂等（:already-closed）。
