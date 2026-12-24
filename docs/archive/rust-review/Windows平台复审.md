# 统一控制台 Rust 重写：Windows 平台复审报告（编译 / 文件写入 / 并发写 / 路径）

- 复审人：rust-win（子代理）
- 时间：2026-12-06
- 环境：Windows，rustc 1.100.1 / cargo 1.100.1（MSVC），crates 内嵌 SQLite（rusqlite 3.46.0，bundled 编译）
- 活动范围：`D:\统一控制台-rust\`（代码只读）+ 我的副本 `D:\统一控制台\.dev\datacopy\agent1\`（只读引用）
- **未改动**：`D:\统一控制台\`（生产 Node 仓库）、`D:\统一控制台\data\`（真实数据）、`D:\统一控制台-rust\rust\` 下任何源码

---

## 1. 编译结果

| 项目 | 结果 |
|---|---|
| 命令 | `cargo build --workspace`（用 `CARGO_TARGET_DIR=D:\统一控制台-rust\_rustwin_target` 做全量全新构建） |
| 实际编译 crate 数 | 145 |
| 耗时 | **22.72 秒**（全新 target 目录，非缓存命中） |
| 警告 | **0** |
| 错误 | **0** |
| 产物 | 6 个 exe：console-bili / console-douyin / console-mcp / console-memory / console-office / console-supervisor |

说明：仓库里已有 `target/`，直接 `cargo build` 会 0.17 秒“假通过”。为拿到真实数据，我指定了独立 target 目录强制全量编译，上面是那次的结果。

附带跑了测试：

| 项目 | 结果 |
|---|---|
| `cargo test --workspace` | **20 passed / 0 failed**（26 个测试二进制，含各 crate 单元测试与 e2e） |

MSVC 工具链方面没发现问题：`rusqlite` 的 `bundled` 特性自行编译 SQLite 源码也能干净通过，说明 C 编译链（MSVC cl.exe）可用。

---

## 2. 各项检查结论与证据

### 2.1 覆盖写（原子性）——**结论：主路径做对了，一个 Windows 回退分支有信息丢失风险**

写入口清点（全 workspace）：

| 位置 | 写法 | 原子性 |
|---|---|---|
| `rust/crates/console-shared/src/store.rs:11` `write_json_atomic` | 唯一临时名 → `sync_all` → `rename`；Windows 上 rename 失败时回退 `remove_file` + 再 rename | 有 |
| `rust/crates/console-bili/src/per_agent.rs:221-230` | 同样：临时文件 + `sync_all` + `rename` | 有 |
| `rust/crates/console-office/src/data.rs:115` `append_message` | **直接 append 追加**（追加型账本，不该用 rename） | 追加语义本来就没问题，但有并发缺陷，见 2.2 |
| `rust/crates/console-office/src/data.rs:259` `log_event` | 直接 append | 同上 |
| `rust/crates/console-shared/src/logs.rs:70` | 直接 append | 同上 |
| `rust/crates/console-mcp/src/server.rs:874` | `std::fs::write` 写图片附件 | 一次性新建文件，不覆盖已有内容，风险可接受 |

**实测证据**（我写的探针，调用的是被复审代码本身的 `write_json_atomic`）：

```
[atomic_ok]  file exists = true
[atomic_ok]  content = { "a": 1, "b": "中文-测试" }        ← 覆盖旧内容成功，中文正常
[atomic_ok]  leftover tmp files = []                        ← 正常路径不留 .tmp 残渣
[atomic_ok]  write to dir-occupied path => true (err)       ← 目标被目录占住时确实报错
[atomic_ok]  dir contents after failed write = ["blocked.json", "state.json"]
                                                            ← 失败后目标仍是"目录"，没有半截文件
[concurrent_atomic] 8 writers x 40 rounds
[concurrent_atomic] final parseable = true
[concurrent_atomic] winner writer = Some(2), field count = 4002 (expect 4002)
[concurrent_atomic] distinct writer-values among k* = 1 (must be 1)   ← 320 次并发覆盖写，落盘始终是完整单版本
[concurrent_atomic] write errors = 0
[concurrent_atomic] leftover tmp files = 0
```

**"写到一半会不会留半截文件"** 这个问题的答案是：**正常的进程崩溃场景不会**。因为内容先写到临时文件，`sync_all` 落盘后才 rename；rename 是元数据操作，要么成功要么没发生。我做了 320 次高并发覆盖写，最终文件永远是某一个完整版本（4002 个字段齐全、没有混入其他写者的值）。

**但有一个真实缺陷**（详见问题清单 D1）：`store.rs:34-45` 的 Windows 回退分支是
```rust
if file.exists() { let _ = fs::remove_file(file); if fs::rename(&tmp, file).is_ok() { return Ok(()); } }
```
`remove_file` 与 `rename` 之间有一个窗口期：目标文件已被删除、新文件还没就位。此刻若进程崩溃或并发读者打开文件，就会出现**目标文件不存在**。实测（独占句柄模拟并发写者）：

```
[atomic_fail] write while exclusively held => is_err = true
[atomic_fail] error = 拒绝访问。 (os error 5) kind=PermissionDenied
[atomic_fail] target still readable = false
[atomic_fail] target READ FAILED = 另一个程序正在使用此文件，进程无法访问。 (os error 32)
[atomic_fail] leftovers = ["busy.json"]
```
注意这次`error`报的是 os error 5，且目标文件仍在（只是被别人独占）；但**回退分支被走进时**，`remove_file` 已执行、`rename` 仍失败的情况会让目标彻底消失。更稳妥的是 `ReplaceFileW` / `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`，Windows 上可以原子替换。

### 2.2 并发写 —— **结论：SQLite 完全正确；账本文件并发写有阻断级缺陷**

#### (a) SQLite 并发写：**做对了，且有对照实验证明**

清单里要求的两条，逐条核对：

| 要求 | Rust 实现 | 证据 |
|---|---|---|
| `busy_timeout` = 5000 | `rust/crates/console-office/src/wake.rs:309` | `conn.busy_timeout(Duration::from_millis(5000))` |
| 读 `MAX(queue_order)` 与 `INSERT` 同一事务 | `wake.rs:322-342` | `transaction_with_behavior(Immediate)` → `SELECT COALESCE(MAX(queue_order), -1) + 1` → `INSERT` → `commit()`，全在一个事务内 |

其余 SQLite 连接也都设了（`console-memory/src/db.rs:208-209`、`buckets.rs:119-120`、`emotion.rs:135-136`），且记忆库主连接用 `Arc<Mutex<Connection>>` 串行化，不会有跨线程并发写。

**实测对照实验**（我写的探针用真实 SQLite 多连接复刻 `queue_direct_to_codex` 的事务写法）：

```
--- A. 正确写法 8 线程 x 25 次 ---
  期望 200 条，成功 200，失败 0
  实际落库 200 条，distinct(queue_order)=200，max(order)=199
  无冲突且无空洞 = true

--- B. 反例：无 busy_timeout + 拆开写 8 线程 x 25 次 ---
  期望 200 条，成功 169，失败 31
  失败样本：UNIQUE constraint failed: queued_items.thread_id, queued_items.queue_order

--- C. 正确写法 32 线程 x 20 次 ---
  期望 640 条，成功 640，失败 0
  实际落库 640 条，distinct(queue_order)=640，max(order)=639
  无冲突且无空洞 = true
```

结论明确：Rust 版**没有**复现旧 Node 的坑。32 线程 × 20 次高压下 640/640 成功，`queue_order` 连续无空洞无重复；反例则 31 条撞唯一索引。

**一处需要澄清的事实**（避免报告写错）：`rusqlite` 新建连接**默认 `busy_timeout` 已经是 5000ms**。实测：
```
rusqlite 新连接默认 PRAGMA busy_timeout = 5000 ms
```
所以代码里显式写 5000 与默认值恰好一致——设置是对的、建议保留（不依赖默认值更稳），但它不是"修复了原来的问题"的关键；关键在 `BEGIN IMMEDIATE` 与同事务。

#### (b) 账本文件（`messages.jsonl`）并发写：**阻断级缺陷，已端到端复现**

`rust/crates/console-office/src/data.rs:115-138` 的 `append_message`：
```rust
let existing = self.read_messages();                       // 117: 读全文件
let next_seq = existing.last()...unwrap_or(0) + 1;         // 118-122: 算下一个 seq
let mut f = OpenOptions::new().create(true).append(true)...; // 129-132: 重新打开追加
writeln!(f, "{line}")?;                                    // 135: 分两次写
```

三个问题叠在一起：

1. **无锁**：整个函数没有任何互斥。HTTP 层（`http_api.rs:54-67`）也没有全局锁，多请求会真正并发进来。
2. **读-改-写竞态**：先读全文件算 max seq，再追加。两个请求同时读到同一个 max，就会算出同一个 seq。
3. **`writeln!` 把一行拆成两次 write 系统调用**：并发交织时半行就写进去了。

**端到端实测**（16 个并发客户端 × 10 条合法消息，走真实的 `/api/message` → `invoke_tool` → `append_message` 链路）：

```
[http_race] 16 clients x 10 messages = expect 160 lines
[http_race] HTTP 200 count = 160, request errors = 0        ← 全部成功返回 200
[http_race] file lines = 136, parseable = 118, TORN/BAD JSON LINES = 18
[http_race] distinct seq = 44, duplicated seq count = 29
[http_race] duplicated seq (first 15) = [3, 4, 5, 7, 9, 10, 11, 12, 14, 15, 18, 19, 20, 21, 22]
```

解读（判据是"真消费方拿到什么"）：

- 调用方拿到 **160 个 HTTP 200 + `ok:true`**，以为全部记账成功。
- 实际账本只有 136 行，其中 **18 行是坏 JSON**——`read_messages()`（`data.rs:105-113`）用 `.filter_map(...ok())` 把它们**静默丢弃**，读消息的人永远看不到这 18 条。
- 160 条消息只产生了 **44 个不同 seq**，29 个 seq 值被重复占用。任何按 seq 做增量拉取 / 去重（`readMessages({sinceSeq})` 的语义）的消费方都会**漏消息**。

**`writeln!` 是不是真凶**（单独对照实验，8 线程 × 40 次，3 轮）：

```
--- 第 1 轮 ---  A. writeln! 分两次写（现状）: 行数=264 坏行=48   B. 拼好再 write_all 单次写: 行数=320 坏行=0
--- 第 2 轮 ---  A. writeln! 分两次写（现状）: 行数=246 坏行=61   B. 拼好再 write_all 单次写: 行数=320 坏行=0
--- 第 3 轮 ---  A. writeln! 分两次写（现状）: 行数=246 坏行=65   B. 拼好再 write_all 单次写: 行数=320 坏行=0
```
改成"拼好含 `\n` 再单次 `write_all`"后，320/320 行全部完整。所以撕裂是可修的（但 seq 竞态仍需加锁/单写者，改 `write_all` 只解决坏行、不解决 seq 重复）。

**与旧 Node 版对照**（这决定了严重度）：旧版 `backend/office/data-layer.js:121` 用 `fs.appendFileSync`，Node 是单线程事件循环 + 同步 IO，同一进程内天然串行，写不出交错的半行。旧代码注释也明说账本是"**单写者无锁**"设计（`data-layer.js:22`、`:92`）。Rust 版把同样的"无锁单写者"假设搬到了**真并发的多线程运行时**上，这个前提就不成立了 —— 属于重写过程中**新引入**的回归，不是继承问题。

### 2.3 路径处理（Windows 分隔符 / 长路径 / 中文路径）—— **结论：全部正常**

实测（调用被复审代码的 `write_json_atomic` 与 `append_message`）：

```
[中文空格]   chars=55   write=Ok("OK") readback=OK(49B)
[全角符号]   chars=61   write=Ok("OK") readback=OK(49B)      ← 「统一控制台（4.0）」这类全角括号正常
[接近260]    chars=206  write=Ok("OK") readback=OK(46B)
[超过260]    chars=320  write=Ok("OK") readback=OK(46B)      ← 超 MAX_PATH 也能写（Rust std 自动加 \\?\ 前缀）
[含..的路径] chars=55   write=Ok("OK") readback=OK(51B)      ← 正确规范化，落盘到上一级
[cnpath] append_message => Ok({"id":"cn-1","seq":1,"text":"中文消息",...})   ← 中文内容 + 中文路径 append 正常
```

中文路径、空格、全角符号、超长路径、含 `..` 的路径都没问题，`to_string_lossy()` 在报告路径处传入给前端也正常。

额外查过的两项（结论：**不构成问题**，写出来是为了避免重复排查）：

- **大小写不区分**：实测 `State.json` 和 `state.json` 只落 1 个文件（互相覆盖）。这在 Windows 上是隐患，但本项目里所有会当文件名用的 id 都经过 `normalize_agent_id`（`console-shared/src/identity.rs:6-37`）归一化成小写 `[a-z0-9_-]`，所以撞不上。
- **尾随点/空格、保留名 CON**：实测均能正常写入（Rust 走 `\\?\` 路径，绕过了 Win32 的裁剪与保留名规则）。项目里文件名都是代码拼的固定串，也不会碰到。

**一处真实的编码现象**（建议但不紧急，见 R3）：直接运行 `console-office.exe` 时 stdout 打印的中文路径是乱码：
```
office-bridge listening on http://127.0.0.1:19501 data=D:\缁熶竴鎺у埗鍙?rust\...
```
这是控制台代码页（GBK 终端 vs UTF-8 输出）的问题，不影响 HTTP 响应里的中文（`/health` 返回的 `dataRoot` 中文是正确的）。

---

## 3. 问题清单（按严重度）

### 🔴 阻断

**B1. 办公室账本并发写会丢消息、产生坏行、seq 重复**

- 位置：`rust/crates/console-office/src/data.rs:115-138`（`append_message`），`data.rs:105-113`（`read_messages` 静默丢坏行）
- 现象（实测）：160 个并发请求全部返回 `ok:true`，账本只有 136 行，其中 18 行坏 JSON 被静默丢弃，44 个不同 seq 承载 160 条消息。
- 影响：消息丢失且**无任何报错**；按 seq 增量同步的下游（含前端"今天的新消息"）会漏。
- 根因：无锁 + 读-改-写算 seq + `writeln!` 拆两次写。
- 为什么算阻断：数据损坏 + 静默丢失，且调用方全程看到成功。
- 建议方向（不在此次范围内实施）：`append_message` 加进程内互斥（`Mutex`/单写者任务）保证"算 seq + 写"串行；写入拼成含 `\n` 的单次 `write_all`；若要多进程安全则改用文件锁或引入 SQLite/独立序号服务。

### 🟠 缺陷

**D1. `write_json_atomic` 的 Windows 回退分支有"文件消失"窗口**

- 位置：`rust/crates/console-shared/src/store.rs:34-45`
- 现象：rename 失败时先 `remove_file` 再 rename；两步之间目标文件不存在。若此时进程崩溃，或并发读者恰好打开，会读到"文件不存在"。
- 实测关联证据：独占句柄场景下写入正确返回 `os error 5 / PermissionDenied` 且留有残留（`[atomic_fail] leftovers = ["busy.json"]`），说明回退路径确实会被触发。
- 影响：并发写同一 JSON 状态文件时（如 `bridge-state.json`、`members.json`、`tasks.json`），读者可能短暂看到文件缺失，进而被当作"无数据"处理。
- 建议方向：Windows 用 `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` / `ReplaceFileW` 做原子替换；或至少把失败信息保留（当前 `let _ = fs::remove_file(file)` 吞掉了原始错误）。

**D2. 同一批 JSON 状态文件也是"读-改-写"无锁**

- 位置：`data.rs:170-178`（`upsert_task`：`list_tasks()` → 改 → `save_tasks()`）、`data.rs:252-257`（`save_members`）、`bridge.rs:199-208`（`save_bridge_state`）
- 现象：并发 upsert 两个不同 task，后写者会覆盖前者的结果（经典 lost update）。原子 rename 只保证"文件不半截"，**不保证"不丢更新"**。
- 与 B1 的区别：这类文件写入频率低、单条数据小，实际触发概率低于账本，故降为缺陷而非阻断。
- 说明：**未做实测复现**（构造真实并发 upsert 场景成本高于收益），结论来自代码路径，按"推断"标注。

### 🟡 风险

**R1. 数据迁移是独立任务，切换前必须显式处理**

- 事实：Rust 版账本文件叫 `messages.jsonl`（`data.rs:86`），旧版叫 `board.jsonl`（`backend/office/data-layer.js:26`）。我用副本里的真实 `board.jsonl`（1229 条）启动 Rust 版并成功发了一条消息，实测：
  ```
  === office 目录 ===
  board.jsonl    1727807     ← 历史账本，原封不动
  messages.jsonl     218     ← 新消息写这里，seq 从 1 重新开始
  HTTP 200 {"data":{"seq":1,...},"ok":true}
  ```
- **这不是缺陷**：`docs/design/rust-local-layout.md:12` 写明"不自行回退到旧版目录……以后在副本上验证迁移，再切换正式实例"，即全新 `local/data` 是有意设计。
- 风险在于：Rust 版**不会**读旧 `board.jsonl`，也不会提示"你有 1229 条历史消息没迁过来"。切换后如果忘了迁移，历史消息在前端会直接"消失"，且 seq 从 1 重来会让"按 seq 增量"的下游误判。

**R2. `synchronous` 设置两套不一致**

- `console-memory/src/db.rs:209` 只设 `journal_mode=WAL`，没设 `synchronous`；`buckets.rs:120` 设了 `PRAGMA synchronous = 2`（FULL，更保守）。
- 从崩溃耐久角度看两者都安全（FULL 更慢更稳），**不构成正确性问题**。只是同一系统里两种策略并存，建议明确统一，避免以后有人按"另一处也这么写"去改。

**R3. 控制台输出中文乱码（仅日志/终端显示，不影响数据）**

- 现象见 2.3。影响排查体验：直接跑 exe 时中文路径在终端不可读。

---

## 4. 我**没能验证**的部分及原因

| 项目 | 原因 |
|---|---|
| 真实的**多进程**并发写（两个 Rust 服务进程写同一账本） | 多进程场景需要额外编排，且会触碰"同一数据目录只能一个写者"的设计前提；本次只在单进程多线程范围内做到了端到端复现。结论仅覆盖单进程。 |
| 电力中断 / 强制杀进程下的**掉电一致性** | 无法安全地在本机做真正的断电测试；只能从代码（`sync_all` 在 rename 之前）推断，未做实测。 |
| `bridge-state.json` / `members.json` / `tasks.json` 的**并发丢失更新（D2）** | 需构造精确的交错时序；已在报告中明确标注为"代码路径推断，未实测复现"。 |
| **完整的 supervisor 起服务链路**（supervisor → 各子服务） | supervisor 会 `mint_internal_token` 并拉起真实服务、绑定默认端口（19395/8787/19391 等），与正在运行的生产实例冲突，超出"不碰生产环境"的约束。我改为只启动单个 `console-office` 并用副本数据根测试。 |
| 记忆库的**真实并发压测**（多 agent 同时写） | 记忆库主连接是 `Arc<Mutex<Connection>>` 串行化，从结构上不存在跨线程并发写；且跑真实记忆写入需要模型/权重资源。仅做了代码核对，未做压测。 |
| **B站 / 抖音 / MCP** 的 Windows 相关行为 | 不在本次清单第①项范围（编译/文件写入/并发写）。 |
| 生产实例在真实负载下的账本并发表现 | 本次活动严格不碰 `D:\统一控制台\data\`，未对生产发起任何请求，因此没有生产环境的真实数据。 |

---

## 5. 复现方法（供复核）

所有探针都在 `D:\统一控制台-rust\_rustwin_probe\`（**独立于 workspace，未改动任何项目文件**），构建与运行：

```
$env:PATH = "$HOME\.cargo\bin;$env:PATH"
$env:CARGO_TARGET_DIR = "D:\统一控制台-rust\_rustwin_target"
cargo build --manifest-path D:\统一控制台-rust\_rustwin_probe\Cargo.toml
```

| 探针 | 验证内容 |
|---|---|
| `probe atomic-ok` / `atomic-fail` / `concurrent-atomic` | 原子写正常路径、Windows 回退分支、320 次并发覆盖写 |
| `probe append-race` | `append_message` 直接并发（8×30） |
| `probe longpath` / `cnpath` | 长路径、中文路径 |
| `http_race` | 走真实 HTTP 链路的端到端并发（16×10）→ **B1 的复现命令** |
| `sqlite_race` | SQLite 正确写法 vs 反例对照（8/32 线程） |
| `busy` / `pragma` | `busy_timeout` 实际行为与 rusqlite 默认值 |
| `torn` | `writeln!` vs 单次 `write_all` 的撕裂对比 |
| `paths` | 中文/长路径/大小写/尾随点/保留名/`..` |

全量编译日志：`D:\统一控制台-rust\_build_fresh.txt`；全量测试日志：`D:\统一控制台-rust\_test_out.txt`。

---

## 6. 一句话总结

编译**干净通过**（145 crate / 22.7s / 0 警告 / 0 错误），**SQLite 并发写完全做对了**（`BEGIN IMMEDIATE` + 同事务 MAX+INSERT，32 线程 640/640 无冲突），路径处理**没有 Windows 平台问题**（中文、超 260 字符都正常）。**唯一阻断问题是办公室账本 `messages.jsonl` 的并发写**：无锁 + `writeln!` 拆两次写，实测 160 个成功请求只落 136 行、18 行坏 JSON 被静默丢弃、seq 大量重复——这是重写引入的回归，旧 Node 版靠单线程事件循环规避了它。
