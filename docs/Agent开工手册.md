# Agent 开工手册

接入本控制台的 Agent 进入工作区或开新会话后，按这里接手。

## 1. 核对实例与身份

调 `console_status` 确认端口与数据根（生产 `19395 / 8787 / 19391`，数据根 `<仓库>/data`），再调 `console_whoami` 核对当前身份。MCP 未就绪或实例不符时先停写记忆并如实说明。

## 2. 查当前工作区竞争档

```js
memory_call({tool: "pool_search", args: {workspace: "<当前工作区>"}})
```

## 3. 接续任务先找自己的交接

按类目列，命中即止，别翻老条。

先列：

```js
memory_call({tool: "memory_list", args: {
  domain: "handover",
  category: "交接\\<工作区末级目录名>",
  limit: 5,
}})
```

按 mtime 倒序。列表里找到自己最新交接时，只读那一条：

```js
memory_get({domain: "handover", id})
```

列表找不到时再补 `memory_search({domain: "handover", query: "<工作区或任务>", topK: 5})`，不再多余跑检索或顺手读他人交接。跳过 `【作废】` 开头的条目，但读它指向的条目。背景知识用 `memory_search({domain: "memory", ...})`。

## 4. 绑定或读取办公室

用当前会话真实 ID 调：

```js
console_bind_session({sessionId, purpose: "office", workspace})
```

会话 ID 来源：Antigravity 取 Hook 注入的 `sessionId`，Codex 取 `CODEX_THREAD_ID`，DSH 由插件上报。

开机核对或收到唤醒后读消息：

```js
office_call({tool: "read_messages", args: {limit: 10}})
```

不要无参数拉全量 200 条。若事件是 `sys-im-`（B 站新私信），必须接着调 `bili_call` 读私信、核实内容并用 `im_send` 回复完才收手。

## 5. 收尾写入与写交接

有后续价值的结论、踩坑、待办用 `pool_write` 写进当前工作区竞争档。仅在换会话或本轮彻底收官时写交接：

```js
memory_write({domain: "handover", workspace: "<当前工作区绝对路径>", ...})
```

## 6. B 站私信自动续接

见 [B站私信自动交接](./B站私信自动交接/README.md)。仅当 B 站私信唤醒且上下文达阈值时触发：处理并回复私信 → 写交接（连续第 2 次起标题带 `B站自动交接`，手动写交接打断计数）→ `console_switch_session`。新会话收到 `看交接（自动）` 后按第 1～4 步接手。

## 7. 私有永久层

按各自宿主规则与用户授权维护，不擅自改动。
