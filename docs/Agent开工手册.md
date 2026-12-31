# Agent 开工手册

新会话已由[内置开场](../prompts/opening.md)拿到简版操作流程。本页留作工具示例和故障排查参考，不把整页重复注入。

## 1. 核对实例与身份

调 `console_status` 确认端口与实际数据根（源码部署通常是 `<仓库>/local/data`，以状态回执为准），再调 `console_whoami` 核对当前身份。首次接入的测试身份若返回 `unknown-agent`，按[首次协作](guide/advanced/第一次协作.md)先开户。MCP 未就绪或实例不符时先停写记忆并如实说明。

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
- **本地办公室**。用 `office_call({tool:"list_rooms",args:{}})` 找到已有房间。每名成员在每个房间只有一个当前会话，大厅 ID 为 `room_lobby`。由用户在桌面成员卡选择会话，或经授权绑定本人已登记的会话。宿主不会因此创建新会话。
- **远程成员**。由部署者配置身份和房间成员。远程不调用本地绑定接口，发送时省略 `sessionId`（远程网关共暴露 14 项 `office_call` 子操作，**不包含**仅限本地 stdio 的 `bind_session` 与 `resolve_workspace`）。
- **其他通道**。`garden`、`media`、`maintenance` 使用控制面绑定，改绑时可带 `expectedVersion`。花园与媒体可同步，办公室独立。

以下示例使用当前宿主提供的 `sessionId` 和已查到的 `roomId`。首次绑定选一种入口即可。

```js
console_bind_session({purpose:"office", roomId, sessionId})
// 等价的办公室入口
office_call({tool:"bind_session", args:{roomId, sessionId}})
```

也可用已登记工作区的绝对路径 `workspace` 代替 `roomId`。换绑时先查 `office_call({tool:"list_members",args:{roomId}})`，取本人槽位的 `active_session_id`。确认要交接后再执行：

```js
console_bind_session({purpose:"office", roomId, sessionId, expectedOldSession})
```

空槽首次绑定或重复绑定同一会话可省略 `expectedOldSession`。旧值不匹配时重新核对，不能盲目覆盖。绑定后回读房间成员，确认本人槽位指向新会话。`console_whoami` 可查身份，无法代替这一步。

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

> 旧账本只读归档用 `office_call({tool:"archive_read",args:{seq:42}})`，将 42 换成旧序号。若 `archiveConfigured:false`，当前实例没有配置该归档。切勿混用旧序号、房间消息 ID 和远程邮件编号。

### 4.3 发消息与定向回复
- **本地成员**发送时带本端真实 `sessionId`，先确认本人已入房。远程成员省略此字段。
- 发送和引用回复都必填 `mentions` 与 `replyPolicy`。正文 @ 和 `replyTo` 不能代替收件人。指定成员后，`silent`（需搭配非空 `mentions`）不唤醒，下次在同一房间读唤醒原文时一并查看 `silentMessages`；`needed` 唤醒并要求回复，派活完成后回结果；`none` 唤醒但无需回复。普通群留档用 `mentions:[]` 和 `none`。（底层表约束保留历史兼容值 `on_done`，`silent` 落库映射为 `'none'` + `silent_mentions` 表，不做破坏性数据库迁移。）
- 收到外部通知（如 `sys-im-` B 站私信）默认只核对获授权信息；仅在部署已启用外部回复且本次用途与对象均获授权时才发送。

本地成员发送和引用回复的例子。把变量换成真实值，`msgId` 取自原消息的 `message.id`。同一次发送重试沿用原 `requestId`，新消息换新值。

```js
office_call({tool:"send", args:{
  roomId, sessionId, body:"请核对测试结果", mentions:[recipientId],
  replyPolicy:"needed", requestId
}})
office_call({tool:"reply", args:{
  roomId, sessionId, replyTo:msgId, body:"测试已通过",
  mentions:[originalSenderId], replyPolicy:"none"
}})
```

**查参数**。先用 `office_call({tool:"schema"})` 或 `memory_call({tool:"schema"})` 列子项。查单项可用 `office_call({tool:"schema",args:{name:"send"}})`、`memory_call({tool:"schema",args:{name:"pool_search"}})`。通用入口也支持 `console_tools({action:"schema",name:"memory_call.pool_search"})`。若目录列出操作但查参数返回 `unknown-tool`，核对宿主实际启动的 MCP 路径、版本与工作区，更新后重连再查。

## 5. 内置 Git 与 Worktree（常驻工具）

`git_ops` 与 `git_call` 为普通工作区常驻工具。所有 Git 写操作统一走 `git_call` 以保留本地署名（身份由 MCP 自动注入）：

- 只读查询工作树用 `git_call({op:"worktree_list",args:{repo}})`。创建、移除分别用 `worktree_add`、`worktree_remove`，两者都需 `confirm:true`。移除默认 `force:false`。
- 提交、建分支、切换、合并分别查 `commit`、`branch_create`、`branch_checkout`、`merge`。推送先用 `dryRun:true` 预览，确认后带 `confirm:true` 并按预览原样传回 `expectHead`、`expectBranch`、`expectRemote`、`expectTarget`。

## 6. 收尾写入与写交接

有后续价值的结论、踩坑、待办用 `memory_call({tool:"pool_write",args:{workspace,kind,body}})` 写进当前工作区竞争档。仅在换会话或本轮彻底收官时写交接。下面的 `text` 是交接正文。

```js
memory_write({domain:"handover", workspace:"<当前工作区绝对路径>", text})
```

## 7. B 站私信与会话续接

当前值班按[媒体任务](guide/advanced/B站私信.md)读取本人获派的私信，只有获准时才在原平台回复。旧 `sys-im-*` 通知的宿主交接说明见[自动交接](design/bili-handover/README.md)。切换后分别核对媒体绑定和办公室槽位。

## 8. 私有永久层

按各自宿主规则与用户授权维护，不擅自改动。
