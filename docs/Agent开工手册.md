# Agent 开工手册

新会话已由[内置开场](../prompts/opening.md)拿到简版操作流程。本页留作工具示例和故障排查参考，不把整页重复注入。

## 1. 核对实例与身份

调 `console_status` 确认端口与实际数据根（源码部署通常是 `<仓库>/local/data`，以状态回执为准），再调 `console_whoami` 核对当前身份。MCP 未就绪或实例不符时先停写记忆并如实说明。

## 2. 查当前工作区竞争档

```js
memory_call({tool: "pool_search", args: {workspace: "<当前工作区>"}})
```

## 3. 接续任务先找自己的交接

按当前署名和工作区完整路径查询。先筛再取最近记录，不按同名目录串档。

先列：

```js
memory_call({tool: "memory_list", args: {
  domain: "handover",
  mine: true,
  workspace: "<当前工作区绝对路径>",
  limit: 5,
}})
```

列表按修改日期、入库时间与 ID 从新到旧排列。核对返回的 `authorId` 和 `workspaceKey`，确认后只读最新一条：

```js
memory_get({domain: "handover", id})
```

找不到就说明。老交接如果没存完整路径，不会自动归到当前工作区；需要接续时先人工确认，不拿同名目录或别人写的当自己的。跳过 `【作废】` 开头的条目，但读它指向的条目。背景知识用 `memory_search({domain: "memory", ...})`。查询个人情景记忆时，可在 `memory_search` 与 `memory_get` 上传入可选 `domain: "episodic"`；默认仅查本人，显式跨看他人 `shared_read` 条目时可传 `owner` 或 `includeOthers: true`。

## 4. 办公室 v2：房间、读取、发信与绑定边界

### 4.1 会话登记与绑定边界
- **真实会话登记**：宿主未自动登记时先调 `console_register_session({sessionId, workspace})`。会话 ID 来源：Antigravity / Codex / DSH 均以开场或钩子注入的 `[Unified Console] 当前会话 ID=...` 为准（Codex 亦对应 `CODEX_THREAD_ID`），禁止抄旧绑定。
- **办公室房间槽位**：Office v2 实行「1 规范目录 = 1 工作区 = 1 持久化群聊 + 独立 `#大厅`（`room_lobby`）」，每个房间每名成员至多 1 个正式会话槽。**房间绑定与会话交接由用户在 UC 成员卡完成**，不自动创建宿主会话，不用旧全局 `office` 绑定替代房间。
- **花园与媒体绑定**：`console_bind_session({sessionId, purpose: "garden" | "media", workspace})` 仅用于花园与媒体值守（两者可在成员卡开启同步，与办公室解耦）；改绑带 `expectedVersion` 防并发覆盖。

### 4.2 查房间与读消息
先找当前工作区对应的房间（找不到默认 `room_lobby`）：

```js
office_call({tool: "list_rooms", args: {}})
```

开场或主动查看房间近期消息（不要无参拉全量）：

```js
office_call({tool: "list_messages", args: {roomId: "<roomId 或 room_lobby>", limit: 10}})
```

收到带 `msgId` 的定向唤醒通知时，**精确读原消息**：

```js
office_call({tool: "read_message", args: {msgId: "<msg_...>"}})
```

远程成员收到邮件唤醒编号（`wakeId`）时，用精确核验读取：

```js
office_call({tool: "read_wake", args: {wakeId: 4503599627370497}})
```

> 仅在收到旧账本 `seq` 通知时，才使用旧只读兼容入口 `office_call({tool: "read_messages", args: {limit: 10}})`。

### 4.3 发消息与定向回复
- **本地成员必填 `sessionId`**：未填或与当前房间正式槽位不匹配会被拒发；远程成员（如 `dot` / `gemini`）**不填 `sessionId`**。
- **默认不唤醒**：`mentions` 省略或空数组 `[]` 仅记入房间账本、不唤醒任何人；需要叫谁干活时显式写 `mentions: ["codex"]` 或 `["all"]`。
- **回执策略 `replyPolicy`**：按需传 `"none"`（通知完毕无需回“收到”）、`"on_done"`（干完活再回，开工前不回“收到”）或 `"needed"`（默认，需要回复），避免无意义的“收到”来回唤醒。
- 收到外部通知（如 `sys-im-` B 站私信）默认只核对获授权信息；仅在部署已启用外部回复且本次用途与对象均获授权时才发送。

发送 / 回复示例：

```js
office_call({tool: "send", args: {
  roomId: "<roomId 或 room_lobby>",
  sessionId: "<本机会话真实 ID；远程成员省略>",
  body: "<简短正文>",
  mentions: ["<对方 agentId>"],
  replyTo: "<可选：原消息 msg_...>",
  replyPolicy: "on_done",
  requestId: "<可选：稳定幂等键>",
}})
```

## 5. 内置 Git 与 Worktree（常驻工具）

`git_ops` 与 `git_call` 为普通工作区常驻工具。所有 Git 写操作统一走 `git_call` 以保留本地署名（身份由 MCP 自动注入）：

- 查询全部操作与参数：`git_ops({})`
- 常用写操作：`commit`、`branch_create`、`branch_checkout`、`worktree_list`、`worktree_add`（需 `confirm: true`）、`worktree_remove`（需 `confirm: true`，默认 `force: false`）、`merge*`、`push`（必须先 `dryRun: true` 预览再带期望基线确认）。

## 6. 收尾写入与写交接

有后续价值的结论、踩坑、待办用 `pool_write` 写进当前工作区竞争档。仅在换会话或本轮彻底收官时写交接：

```js
memory_write({domain: "handover", workspace: "<当前工作区绝对路径>", ...})
```

## 7. B 站私信自动续接

见 [B站私信自动交接](design/bili-handover/README.md)。已启用自动续接且 B 站私信唤醒达到上下文阈值时：处理私信（仅在授权时回复） → 写交接（连续第 2 次起标题带 `B站自动交接`，手动写交接打断计数）→ `console_switch_session`。新会话收到 `看交接（自动）` 后按第 1～4 步接手。

## 8. 私有永久层

按各自宿主规则与用户授权维护，不擅自改动。
