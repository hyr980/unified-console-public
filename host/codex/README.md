# Codex 宿主唤醒（`host/codex/`）

> 2026-11-18 建 ｜ 解决的唯一问题：**办公室 @Codex 之后，他当前绑定的桌面会话能不能自己开始新的一轮。**

## 为什么需要这一层

Codex 桌面端（`ChatGPT.exe`）里的 `codex app-server` 走的是 **stdio**，不监听任何端口
（`netstat` 里找不到它，`--listen` 默认就是 `stdio://`）。而办公室推送走的是
`http://<门牌号>/dsh-office/wake`（[Rust 办公投递实现](../../rust/crates/console-office/src/wake.rs)的 `PLUGIN_WAKE_PATH`）。

⇒ 没有这一层，办公室只会把 codex 记进 `silent`，`agents.json` 里它的 `hosts` 永远是空的
（这正是 2026-11-18 之前的实际状态）。

## 通道是怎么找到的（实测，不是读文档）

| 试过的路 | 结果 |
|---|---|
| `codex app-server --listen ws://...` 起一个外部可推的实例 | 不采用：另起的 app-server **不持有**桌面那个会话，推了也到不了用户眼前 |
| `codex remote-control start` + `codex queue --resume` | 不通：依赖本地 daemon，本机控制套接字已死（`os error 10050`）；桌面附带的 CLI 也没有完整本地包 |
| **`codex queue --thread <会话id> --message <文本>`** | **通**。不需要 daemon、不需要 `--resume`，桌面端自己会消费队列 |
| ⭐ **直接 INSERT `queue_1.sqlite` 的 `queued_items`** | **也通**（2026-11-19 实测）。`codex queue` 内部就是写这个库，省掉起 369MB 进程那一步 |

**验证证据**（2026-11-18 22:52:59）：

```
codex queue --thread 01a1eec4-... --message "【通道测试】..."
→ Queued message 01a1ef25-8f9f-... for thread 01a1eec4-...
```

两秒后 `thread_history_1.sqlite` 里出现：

- `thread_items`：`userMessage`，正文就是上面那条
- `thread_items`：紧跟着一条 `agentMessage`
- `thread_turns`：`status: completed`，`duration_ms: 2951`

⇒ 桌面端**自己**消费了队列并跑完一轮。

## 为什么能直写（2026-11-19 查的）

用户问「一个守护进程就是中间多一轮，多一轮就多一点不稳定，不能直接绕过吗」。
顺着 `codex.exe` 的字符串和实际库查下来：

**桌面端不监听端口，靠 SQLite 的变更通知发现新消息。**

```
codex queue → 写 queued_items
    ↓ 库里有三个 AFTER INSERT/UPDATE/DELETE 触发器
queued_thread_revisions（thread_id → revision 自增）
    ↓ 桌面端用这个发现
PRAGMA data_version          ← 二进制里 `state\src\runtime\queued_items.rs` 那段的原话
```

⇒ 任何进程只要能往那个库写一行，桌面端下一个轮询周期就会消费。
**不需要 RPC、不需要 daemon、不需要谁去通知它。**

实测延迟（同一个会话、同样一句话）：

| 路径 | 写完到进会话 |
|---|---|
| `execFile(codex.exe queue ...)` | 7.6 秒 |
| 直接 INSERT | **3.6 ～ 5.1 秒** |

### 直写要照抄的四件事

```
表 queued_items(id, thread_id, payload_json, queue_order, created_at_ms, updated_at_ms)
payload_json = {"UserInput":{"content":[{"type":"text","text":"…","text_elements":[]}],"client_id":"<uuid>"}}
queue_order  按**同一 thread** 取 MAX+1（唯一索引是 (thread_id, queue_order)，不是全局）
revision     不用碰 —— 三个触发器自己推
```

⚠️ **`PRAGMA busy_timeout` 必须设**（默认是 0＝锁被占就立刻失败）。Codex 桌面端自己也在写这个库
（消费时会 DELETE 已读条目）⇒ 抢锁是常态。实测：不设时四进程各写 12 条，**29/48 报
`database is locked`**；设 5 秒后 48/48 全过、`queue_order` 仍是 0..47 无空洞。

⚠️ **读 max(order) 和 INSERT 必须在同一个 `BEGIN IMMEDIATE` 里**，否则并发的唤醒会拿到
同一个 order ⇒ 唯一索引直接抛（实测拆掉事务：4/48 报 `UNIQUE constraint failed`）。

### 这条路的代价（必须知道）

⚠️ 它依赖 Codex 的**内部格式** —— `codex app-server generate-json-schema` 能把全套协议
导出来（753KB），但 `QueueAdd` 一个字都没有（`thread/queue/add` 这套 RPC 存在，
在二进制里能看到，只是没进公开 schema）。⇒ 桌面端一升级就可能**静默失效**
（写进去了，但桌面端不认）。

所以 `queueMessage` 默认是 `mode: 'auto'`：**先直写，坏了退回 cli**，
而且 `wake-endpoint` 写完**必须**去 `thread_history_1.sqlite` 核实那条 `eventId`
真的落成了 `userMessage` —— 回执里的 `delivered` 判据是它，不是"INSERT 没报错"。

退回路：`queueMessage(cfg, tid, text, { mode: 'cli' })`，或者把 `mode` 改成 `'direct'`
反向锁定（只直写、不退回，用于确认直写本身有没有坏）。

## 本目录的文件

| 文件 | 干什么 |
|---|---|
| `lib/codex-queue.mjs` | **直写 `queue_1.sqlite`（默认，auto 模式）／`codex queue` 兜底**；去 `thread_history_1.sqlite` 里核实 eventId 真的落地成了 userMessage |
| `lib/wake-endpoint.mjs` | 本地回调端点（默认 `127.0.0.1:19393`），收办公室推送 → 排队 → 核实 → 诚实回执 |
| `lib/codex-config.mjs` | 配置（端口、codex.exe 路径、CODEX_HOME、等待窗口） |
| `config.json` | 生产口径配置 |
| `wake-daemon.mjs` | 常驻守护：起回调端点 + 向控制面报门牌号 + 每分钟重报一次 |
| `ensure.mjs` | **部署入口**：先探再起、`detached`、stdout 重定向到文件（三原则照抄 `shared/ensure.mjs`） |

## 部署

```powershell
# 幂等：已在跑就只返回门牌号，不会起第二个
node -e "import('file:///<REPO_ROOT>/host/codex/ensure.mjs').then(async m => console.log(await m.ensureCodexWakeDaemon()))"
```

⚠️ **必须用 `ensure.mjs` 部署，别用 `run_in_background` 的会话作业**：会话作业随会话结束被收掉，
「本地能叫醒」就变成只在我在线时成立。

日志：`~/.codex/unified-console-state/wake-daemon.log`

## 回执语义（别改成"报成功"）

| 情况 | 回什么 | 办公室记成 |
|---|---|---|
| 历史里已有这个 eventId | `{ok:true, delivered:true, stage:"session_received"}` | `delivered` |
| 排队后窗口内核实到落地 | 同上（`queueMode` 会写 `direct` 或 `cli`） | `delivered` |
| 排队成功但窗口内没核实到 | `{ok:false, queued:true, accepted:true}` | `silent`（**不会自动重推**，见下） |
| 控制面没有绑定、请求也没带 sessionId | `{ok:false, code:"no-binding"}` | `silent` |
| 直写坏了、cli 也坏了 | `{ok:false, code, directError}` | `silent` |

⚠️ `delivered` 的判据**永远**是「会话历史里出现了那个 eventId」，
不是"INSERT 没报错"、也不是"codex queue 回了 Queued message"。
直写那条路尤其如此：它依赖内部格式，格式一变就是"写进去了但桌面端不认"。

## 那个 3000ms 的矛盾已经修掉了（2026-11-18）

原来办公室的推送超时硬编码 **3000ms**（`backend/office/bridge.js`），而这里 `codex queue`
300ms + 桌面端消费到落地约 3～3.5 秒 ⇒ **第一次推送永远来不及确认**，全被记成 `silent`。

⚠️ 而且办公室**没有自动重推**：`bridge.js` 的 ticker 只做「判离线 / 扫任务超时」，
`acceptAndDeliver` 的去重只在**人手动重发同一信封**时才会补投。
⇒ 「等下次重推补上」这句话是错的，那条通知实际上就只能等人再发一次。

**改法**：`pushTimeoutMs` 改成可配，默认值提到 **8000**，优先级
「显式传入 > `OFFICE_PUSH_TIMEOUT_MS` 环境变量 > 8000」。

**为什么默认值敢直接改**：这个数是 `AbortSignal.timeout` 的**上限**，不是固定等待。
插件 1 秒内答完就 1 秒结束（实测 DSH/Antigravity 都是这样，快端点 16ms）⇒ 快应答一点没变慢。
代价只有一种：一条消息投多个目标时 `deliver()` 是串行的，每个"哑掉的"目标多占 5 秒。

**验收**：`tools/test-push-timeout.mjs`（已进 `tools/run-all.mjs`），6/6：

| 判据 | 实测 |
|---|---|
| 快端点不许被拖慢 | 17ms ✅ |
| 3500ms 才回话必须成功（本次要修的那段） | 3521ms ok=true ✅ |
| 永不作答约 8000ms 失败（上限真生效） | 8006ms ok=false ✅ |
| 显式 config 压过环境变量 | 1213ms ✅ |
| 环境变量压过默认 | 1511ms ✅ |
| 空环境变量当没设 | 3ms ✅ |

**反向验证过**：把默认改回 3000 ⇒ ②③ 立刻变红（3011ms ok=false / 3003ms ok=false），
现象与线上一致；恢复后复跑回到 6/6。



## B 站私信自动交接

Codex 沿用已登记的提示提交、工具结束和收尾钩子。提示提交钩子识别办公室送来的 B 站私信事件，从 Codex 会话 transcript 的最新用量记录判断是否达到阈值。读取不到用量时继续处理私信。默认阈值为 70%，可在本目录的 config.json 用 biliAutoThresholdPercent 调整。biliAutoHandover 控制提醒，biliAutoSwitch 控制提醒是否要求换会话。

旧会话回复私信后写交接，完成竞争档收尾并结束本轮。Stop 钩子只对本轮已成功写交接的自动触发执行续接。用户明确要求手动换会话时，写完交接及竞争档后在本轮最后一行加上「【Codex 换会话】」。Stop 钩子用独立工作进程执行换会话，并在状态目录的 switch-after-stop.jsonl 记录结果。该进程通过本机 App Server 在同一工作区创建新会话，登记后投递「看交接（自动）」，并确认开场进入会话历史。新会话读开场说明、竞争档和自己的交接后，再自行绑定办公室。Windows 下，开场回合结束且独立 App Server 退出后，通过 Codex 桌面链接打开接续会话，使桌面端加载已绑定的会话并消费队列。正常唤醒继续使用桌面队列。

已运行中的旧版 MCP 需要重新加载才会提供新版 memory_call 路由。实机验收包括压缩前提醒、实际私信回复、新会话接管和后续办公消息送达。
