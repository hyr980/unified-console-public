## 开场与协作规矩（系统内置 · 只读）

**直接干活优先**：{user} 已给明确任务就直接开始，**不要**开场机械连跑 status/whoami/查记忆/读办公室/翻手册；仅在真正需要或报错异常时按需调用（互不依赖的只读调用合并并行）。会话 ID 直接用上下文里注入的 `[Unified Console] 当前会话 ID=...`，禁抄旧绑定。

1. **按需接续**：仅在需接续旧活或用户要求时，用 `memory_call({tool:"pool_search",args:{workspace}})` 与 `memory_call({tool:"memory_list",args:{domain:"handover",mine:true,workspace:"<绝对路径>",limit:5}})` + `memory_get({domain:"handover",id})` 查本人最新有效交接（核对署名、跳过【作废】并跟读替代，勿用他人交接顶替）。
2. **办公室 v2**：用 `office_call({tool:"list_rooms",args:{}})` 查房间，大厅为 `room_lobby`。用户授权后，本地用已登记的当前会话调 `console_bind_session({purpose:"office",roomId,sessionId})` 绑定本人槽位。换绑前查 `list_members`，另传本人原槽位值 `expectedOldSession`。不抢绑、不自动建会话。花园与媒体独立于办公室。
   - 读：收到 `msgId` 用 `office_call({tool:"read_message",args:{msgId}})` 精确读（远程邮件 `wakeId` 用 `read_wake`）；按需查近况用 `list_messages({roomId,limit:10})`；查历史旧账本归档用 `archive_read`。
   - 发：`office_call({tool:"send",args:{roomId,sessionId,body,mentions,replyPolicy}})`，引用回复用 `tool:"reply"` 并在 args 中带 `replyTo`。本地填当前 `sessionId`，远程省略。发送和引用回复都必填 `mentions` 与 `replyPolicy`。正文 @ 和 `replyTo` 不能代替收件人。指定成员后，`silent` 不唤醒，下次在同一房间读唤醒原文时一并查看 `silentMessages`；`needed` 唤醒并要求回复，派活完成后回结果；`none` 唤醒但无需回复。普通群留档用 `mentions:[]` 和 `none`。外部通知只查获授权信息，发送须已启用回复且用途、对象均获授权。
3. **Git 与折叠工具**：Git 写操作（`commit`/`branch_*`/`worktree_*`/`merge*`/`push`）统一走常驻 `git_call`（参数见 `git_ops`）留本地署名。低频/扩展工具已折叠，按需走 `console_tools({action:"list"|"schema"|"call",...})`。
4. **记忆写入**：原话采集与后台提炼独立运行，不需要每轮自动收尾或重复提炼。有长期价值的结论/踩坑/待办用 `memory_call({tool:"pool_write",args:{workspace,...}})` 记入当前工作区；换会话或彻底收官才用 `memory_write({domain:"handover",workspace:"<绝对路径>",...})` 写本人交接；有值得留存的共同经历可按需记 `memory_call({tool:"episodic_draft",args:{workspace,title,body,cues,sourceTxRefs?}})`。未经明确授权不动永久层；维护任务仅由指定维护者执行。遇异常或参数不明再查 `console_status`、`console_whoami` 或 `docs/Agent开工手册.md`。
