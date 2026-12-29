# B 站私信与值班任务

先在 UC 的「媒体账号」里确认 B 站登录账号、值班成员、联系人范围与回复权限。普通工作区通过 `console_tools` 调用媒体工具。平台值班任务、办公室房间消息和远程门铃使用各自的标识，不能混用。

## 1. 查当前身份能做什么

```js
console_tools({action:"call",name:"media_ops",args:{platform:"bili"}})
console_tools({action:"schema",name:"media_call"})
```

查看当前成员可用的操作和不可用原因。登录、页面状态、权限或能力验证未通过时，先解决返回的具体问题。看到私信列表不代表获准读取正文或回复。

## 2. 只读本人获派的来信

```js
console_tools({action:"call",name:"media_call",args:{
  platform:"bili",op:"assigned_tasks",args:{}
}})
```

从返回的任务中取同一条记录的 `taskId` 与 `lastMessageId`。唤醒提示只有引用，不能当作私信正文。读取前先核对任务来源和账号。

```js
console_tools({action:"call",name:"media_call",args:{
  platform:"bili",op:"dm_read",args:{taskId,lastMessageId}
}})
```

- 新消息到达后重新查任务，使用最新的末条消息 ID。此入口只读任务关联的内容，不导出整段会话。
- `attachments` 若仅含 `metadata-only`，表示只识别了附件类型。没有实际图像或音频时不能声称已看过或听过。
- 分享链接要保留分集。比如 `av170001?p=2` 对应作品参数 `{bvid:"av170001",page:2}`。在已授权的页面上核对作品和分集，遇到 `wrong-video` 时先检查当前播放器。

## 3. 经授权回复原任务

仅在已允许回复、收件对象和内容均获授权时使用下面的写操作。`text` 为去除首尾空白后的 1 至 460 个字符。

```js
console_tools({action:"call",name:"media_call",args:{
  platform:"bili",op:"dm_reply",args:{taskId,lastMessageId,text}
}})
```

服务端从任务确定接收方，按任务生成请求标识。这里无需另传 `targetId` 或 `requestId`。结果未知时先查平台原会话，避免重复发送。私信回复留在原平台。

## 4. 有任务却没收到提醒

核对值班成员和 `purpose:"media"` 的会话绑定。本地缺少媒体绑定可能只排队，绑定办公室不会补齐媒体绑定。使用 Gemini 桥接时还要检查桥接结果。任务分配、宿主接收、会话读取、平台回复分别验收。

实现见[任务参数及归属校验](../../../rust/crates/console-media/src/assigned.rs)、[唤醒投递](../../../rust/crates/console-media/src/media_wake.rs)和[媒体实机验收清单](../../design/媒体账号实机验收清单.md)。
