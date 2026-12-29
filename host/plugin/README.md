# @dsh/console-host —— 统一控制台接入插件（Host 侧）

> 2026-11-17 ｜ 一个插件替代原来的「记忆库插件 ＋ 办公室插件」两个 spawner

## 它解决什么问题

4.0 之前：记忆库靠 `memory3` 插件的 `autoSpawn` 起后端，办公室靠 PowerShell 壳起后端。
两个 spawner 各管一个、互不知情 ⇒ 谁当唯一启动者是个死结（架构 §1.4 的调查结论）。

4.0 之后：两个后端都由**托管进程**管，插件只做三件事：

1. **触发启动** —— 打开 Agent 就 `POST /ensure`（幂等，多开几次也只起一套）
2. **上报会话** —— 把当前会话 id、工作区、门牌号报给控制面（绑定只能指向登记过的会话）
3. **接收唤醒** —— 起自己的反向端点，控制面推过来的唤醒经宿主 `sessionController.prompt` 递进会话

⚠️ **它不碰后端进程**：不 spawn、不 kill、不探 pid。后端的生死只归托管进程，
这样才可能做到「关 Agent 不影响服务」（架构 §1 第一条已定要求）。

## 三个不是随手写的点

**启动失败不能挡对话。**
`ensure` 是网络调用，后端可能还没起来、端口可能被占。这条链路任何一环失败，
都只记一笔日志然后放行 —— 让用户先能说话，而不是"服务没起来所以插件报错、插件报错所以
宿主起不来"。代价是启动失败时用户看不到提示，所以失败信息同时写进插件状态，
面板上能查到。

**会话上报是"顺带"的，不是前置条件。**
工具调用时才拿到会话 id（宿主在 `exec.agent` 里给）。所以上报挂在第一次工具调用上，
而不是 apply 时。apply 时根本不知道用户要开哪个会话。

**唤醒的幂等靠事件 id，不靠"记不记得"。**
控制面每次推带 eventId，插件记最近 N 个已处理的 id。重复推同一件事只叫醒一次 ——
否则网络重试会让同一个通知把人叫起来三次。

## 配置

| 项 | 默认 | 说明 |
|---|---|---|
| `agentId` | 从宿主推导 | 我是谁。**稳定 ID**，昵称改了它不改 |
| `nick` | 当前宿主名（缺失时用成员 ID） | 可选接入昵称；记忆署名优先使用成员卡昵称 |
| `model` | `deepseek-v4.1-flash` | 报给控制面 |
| `consoleUrl` | `http://127.0.0.1:19395` | 控制面地址（开发实例改 29395） |
| `port` | `19397` | 本插件的反向端点（门牌号）。固定端口，跨重启不变 |
| `autoEnsure` | `true` | 打开 Agent 是否触发启动 |
| `enabled` | `true` | 总开关 |
| `workspaceSnapshotPollMs` | `60000` | 工作区快照刷新周期（0 只推启动快照） |
| `transcriptIngestEnabled` | `false` | 明确授权后开启原话增量采集；仅采集白名单内容 |
| `biliAutoDiagFile` | 空（默认落 `DSH_HOME/console-host/bili-auto-diag.jsonl`） | B 站交接诊断日志；空串＝不写 |
| `biliAutoHandover` | `true` | B 站私信自动交接总开关（只管"提醒/换会话"，不影响唤醒） |
| `biliAutoThresholdPercent` | `70` | 触发阈值（已用百分比）。README 定的试跑起点 |
| `biliAutoSwitch` | `true` | 是否真开新会话（关掉＝只提醒不换，最小可验版） |
| `subagentPromptFilter` | `true` | 子代理提示词过滤：UC 的永久层记忆、情绪、被动召回、B 站提醒只给顶层主人会话，不灌进 DSH 子代理。设 `false` 恢复旧行为 |

### 子代理提示词过滤（2026-12-25 补）

DSH 的 `subagent` / `subagent_fork` 子代理有自己的简短身份（独立预设），不应该继承「主人」的永久层记忆、情绪、被动召回块和 B 站自动交接提醒。判据在 `lib/prompt-scope.mjs`：会话头 `origin === 'subagent'` 或 `delegationDepth > 0` 即视为子代理；普通 fork / rewind（只有 `parentSession`）不算。过滤在 `console-memory` section、`console-mood` context、`console-unified-recall` context 及 pre-step、`console-bili-auto` context 各自 `text(context)` 里同步判断，取不到上下文一律不过滤（不误伤顶层会话）。设 `subagentPromptFilter: false` 可恢复旧行为。回归：`node tools/test-subagent-prompt-filter.mjs`。

### B 站私信自动交接（2026-11-22 补）

依据 `docs/design/bili-handover/README.md`（用户确认的实现与验收要求）。判据全在
`lib/bili-auto-handover.mjs`（纯函数），接线在 `lib/index.js`。

**只对 B 站私信那一轮生效。**判据是事件 id 里有没有 `sys-im-`——那是
`backend/bili/lib/im.mjs` 生成私信通知 id 时写死的固定前缀，比在正文里找关键词稳
（话术改过好几次，id 的生成规则没改过）。⚠️ 别用 `source === 'system'` 判：办公室的
系统通知还有上线提醒、维护任务，那样会把它们也拉进来。

**为什么提醒走 `systemPrompt.context` 而不是再 `prompt()`**：唤醒本身就是一次 prompt，
再 prompt 等于插一轮，会把正在处理的那条私信挤到后面。context 是"这次请求顺带带上"。

**没有 tokenMeter 或量不到用量就不提醒**（不猜）。取数顺序照界面口径：
`projectedTokens ?? pressureTokens`。

**工作区两路取**（2026-11-22 自查补）：先读会话记录 `header.cwd`，读不到退到办公室绑定里的
`workspace`，两路都空才拒绝开。⚠️ 只信会话记录会被坑：`ctx.get('sessions').get(id)` 只查
**被 retain 的**会话，界面一切走就取不到 cwd ⇒ 每次都报 `no-workspace`，功能看着装了其实全废。

**`biliAutoSwitch` 管的是"提醒里叫不叫人换"**，不是拦工具：关掉时文案改成「本轮不换会话」，
但 `console_switch_session` 照常可用（人想手动换随时能换）。⚠️ 这个开关第一版写成
"只定义、从没被读取"——死配置，验收脚本一开始也没压到它，补了 ④-g~④-m 才抓住。

**换会话只做两步**（`console_switch_session`）：`ctx.sessions.create({cwd})` 开会话 →
`sc.prompt` 投固定开场「看交接（自动）」。**插件不绑办公室**——README §2 第 5 步明确
「新会话看完交接后，把办公室绑定到自己」。插件提前绑等于把办公室指向一个还没接手过的
空壳：万一新会话读不通交接或压根没起来，办公消息就投进空壳，而旧会话又已经收不到了。
回执里的 `next` 说明"还没绑、归新会话"。

**连续计数只在真写过交接时才 +1**：README §3 的范围是「连续自动交接」，落到实处是
「真交接过」。没写交接直接换会话 ⇒ 计数不动（诊断里记 `bili_auto_switch_without_handover`）。

交接监听器 `onBiliAutoToolResult` 独立维护交接计数，与后台记忆维护无关。

任一步失败都报出是哪一步（`steps.created/prompted`），别只回一句"失败了"。
拿不到工作区就**拒绝开**——宁可不开，也不开到一个不知道哪里的目录。

**诊断读得到**：`console_status` 的 `plugin.biliAuto` 里有 `last`（`known/percent/reached/switch`）、
`armed`（还在等换会话的会话数）、`chain`（按工作区的连续计数）。
⚠️ 这条链路失败是静默的，没有这几格，问"为什么没提醒/没换"只能靠猜。

⚠️ **插件改了要重启 DSH 才生效**（link 软链，无安装副本）。

验收：`node tools/test-bili-auto-handover.mjs`（65 项，不需要后端在跑，脚本自己起假控制面）。
反向验证过十二处，每处都能让对应项变红：阈值恒 false／`isBiliImWake` 恒 true／
第一次就打标签／手动交接不清零／唤醒后不武装／开场正文改一个字／`biliAutoSwitch` 恒 true／
去掉绑定工作区兜底／手动断点只查会话记录／没写交接也计数／插件直接替新会话绑办公室。

**2026-11-22 自查删掉的死代码**：`advanceChain` 原来有一档 `workspace-changed`（"换工作区就清零"），
**没有任何调用方**，而且等价行为在 `auto-done` 分支里已经有了 ⇒ 删掉，判据只剩一处。
同时删掉 `armed.handoverWritten`（只写不读）。

### 后台记忆维护交接（2026-12-23）

后台提炼、归纳、整理由统一维护成员通过维护任务接口处理。宿主不再轮询维护通知、另开维护会话或催促本轮补竞争档；普通记忆读写、显式写交接、办公室、情绪与 B 站自动交接不变。

旧配置中的维护轮询和收尾提醒开关不再触发任何维护行为。升级时可删这些旧配置；旧正数 `maintenancePollMs` 仅用于兼容工作区快照的刷新周期，旧 0 恢复为 60 秒快照刷新，若需要主动关闭周期快照则明确设置 `workspaceSnapshotPollMs: 0`。

### Office v2 崩溃窗口回执与工作区采集

- **事前落盘与只读回查**：调用 `sessionController.prompt` 前同步原子落盘 `unknown` 占位（写盘失败显式报错拒绝调用），确认拒绝/离线才清理；暴露受 `internal.token` 保护的 `GET /console/wake/receipt?deliveryId=...` 供办公室跨重启只读核验，回归：`node tools/test-dsh-office-v2.mjs`。
- **侧栏工作区采集**：`lib/workspaces.mjs` 联合读取 `~/.dsh/storages/workspace.json`（`tables.workspaces` + `tables.environments`）与 `~/.dsh/sessions/`，保留 0 活跃会话的正式侧栏工作区与自定义标题。

### 离线用量与上下文上报

- `lib/usage-reporter.mjs` 离线增量扫描 `$DSH_HOME/sessions/.../session.v4.jsonl.zstd`（严格按 RFC 8878 帧结构切分多帧 zstd，按最后一条 `inherited:true` 的 `session/end-seed` 截断 fork 历史，对 `assistant/message` 与 `compaction/summary` 求 `input + output + cacheRead + cacheWrite` 四项和，含子代理会话），由插件周期上报至办公室 `POST /api/usage`。
- 插件在助手消息落库、上下文压缩及工具调用处节流读取 `tokenMeter.contextPressure(session)`，向 `POST /api/context` 上报实时上下文占用（失败静默，不影响对话）。回归：`node tools/test-host-usage-reporters.mjs`。
