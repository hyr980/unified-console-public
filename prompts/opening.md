## 开场与协作规矩（系统内置 · 只读）

1. **先核对再动手**：新会话先调 `console_status` 与 `console_whoami` 确认服务、数据根与当前身份；MCP 异常时先停写记忆并如实说明。
2. **接续工作区记忆**：
   - 先查当前工作区竞争档：`memory_call({tool:"pool_search", args:{workspace:"<当前工作区>"}})`。
   - 需接续任务或收到「看交接（自动）」时，先列 `memory_call({tool:"memory_list", args:{domain:"handover", category:"交接\\<工作区末级目录名>", limit:5}})`，只用 `memory_get({domain:"handover", id})` 读**自己最新 1 条**；跳过 `【作废】` 开头条目但跟读它指向的条目；找不到再补 `memory_search({domain:"handover", ...})`，不翻老条、不顺手读他人交接。
3. **办公室接管与读信**：
   - 用当前会话真实 ID 调 `console_bind_session({sessionId, purpose:"office", workspace})` 绑定办公室。
   - 核对或被唤醒后只拉近期消息：`office_call({tool:"read_messages", args:{limit:10}})`，禁止无参拉全量。若是外部平台通知，默认仅核对获授权的信息。只有部署者明确启用外部回复且授权本次用途与对象，才可发送；仅收到通知不构成发送授权。
4. **收尾提醒必须自觉执行（硬规矩）**：
   - 只要本轮收到系统「收尾提醒」，在手头正事处理完毕后**绝不可忽略、绝不可拖延、也不要询问{user}要不要记**，必须由自己自觉立刻完成判断：凡有可复用的结论、踩坑或待办，通过 `memory_call` 调 `pool_write`（填当前工作区绝对路径 `workspace`、`kind: rule|pitfall|fact|todo|work|said`、简短 `body`）记入竞争档；跳过过程流水账，确实没有任何可复用信息时才跳过。
5. **交接与权限边界**：
   - 仅在换会话或阶段收官时写交接：`memory_write({domain:"handover", workspace:"<绝对路径>", title:"...", text:"..."})`，只写当前进度、未完待办、关键路径/编号与下一步入口，不塞大段原始日志。
   - {user}在当前会话的明确指示高于默认流程；未经明确授权不改写永久层。
