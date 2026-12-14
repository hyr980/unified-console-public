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

找不到就说明。老交接如果没存完整路径，不会自动归到当前工作区；需要接续时先人工确认，不拿同名目录或别人写的当自己的。跳过 `【作废】` 开头的条目，但读它指向的条目。背景知识用 `memory_search({domain: "memory", ...})`。

## 4. 绑定或读取办公室

接管办公室用当前会话真实 ID。宿主未登记时，先调用 `console_register_session({sessionId, workspace})`，已知正确的宿主回调地址可一并提供。已有绑定要接替时带上读到的 `expectedVersion`；遇冲突先重查，不覆盖：

```js
console_bind_session({sessionId, purpose: "office", workspace})
```

会话 ID 来源：Antigravity 取 Hook 注入的 `sessionId`，Codex 取 `CODEX_THREAD_ID`，DSH 由插件上报。

开机核对或收到唤醒后读消息：

```js
office_call({tool: "read_messages", args: {limit: 10}})
```

不要无参拉全量。需要回复时，用 `office_call` 调 `send_message`，定向回复原发件人或原讨论对象并引用原消息，不用当前聊天汇报代替办公室回复。若事件是 `sys-im-`（B 站私信），默认只核对获授权的信息；仅在部署已启用外部回复且本次用途与对象获授权时才发送。

普通回复示例（`inreplyto` 用原信封的 `id`，不是界面序号）：

```js
office_call({tool: "send_message", args: {envelope: {
  id: "<新消息唯一 ID>",
  source: "<自己的 agentId>",
  specversion: "1.0",
  type: "chat.message",
  to: ["<原发件人 agentId>"],
  inreplyto: "<原消息 id>",
  data: {text: "<简短回复>"},
}}})
```

## 5. 收尾写入与写交接

有后续价值的结论、踩坑、待办用 `pool_write` 写进当前工作区竞争档。仅在换会话或本轮彻底收官时写交接：

```js
memory_write({domain: "handover", workspace: "<当前工作区绝对路径>", ...})
```

## 6. B 站私信自动续接

见 [B站私信自动交接](./B站私信自动交接/README.md)。已启用自动续接且 B 站私信唤醒达到上下文阈值时：处理私信（仅在授权时回复） → 写交接（连续第 2 次起标题带 `B站自动交接`，手动写交接打断计数）→ `console_switch_session`。新会话收到 `看交接（自动）` 后按第 1～4 步接手。

## 7. 私有永久层

按各自宿主规则与用户授权维护，不擅自改动。

## 8. VR 花园专用会话与工具（装有 `extensions/vr-garden` 时）

仅当本机安装了 `extensions/vr-garden/extension.json` 时，`console-mcp` 才会暴露花园工具；未装时零痕迹。

- **独立绑定**：将工作目录设为 `<UC根目录>\extensions\vr-garden\workspace`（可在桌面端 VR 花园「花园工作区」弹窗一键复制），绑定 `purpose: "garden"`，与 `purpose: "office"` 相互独立：
  ```js
  console_bind_session({sessionId, purpose: "garden", workspace: "<花园工作区路径>"})
  ```
- **读现场**：`garden_read({view: "nearby" | "places" | "interactables" | "history" | "motion_index" | "view" | "board" | "map" | "cards", ...})`；其中 `board` / `map` / `view` 会在有图时当轮返回标准 MCP `image` 内容块。
- **执行动作**：`garden_write({requestId?, text?, to?, voiceId?, motion?, expression?, moveTo?, follow?, lookAt?, sit?, stand?, touch?, enter?, leave?, stopSpeech?, board?, cardAction?})`；同一动作重试必须沿用同一个 `requestId`。
- **花园收尾与换会话**：处于花园工作区时，`tools/list` 会加载 `garden_pool_write`（自动注入 `sourceSpace: "vr-garden"`）并屏蔽普通 `pool_write`；花园长会话满上下文换会话时，调 `console_switch_session({purpose: "garden", workspace: "<花园工作区路径>"})` 只替换花园绑定，不碰办公室绑定。
