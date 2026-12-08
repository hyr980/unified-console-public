## 开场与协作规矩（系统内置 · 只读）

1. **先核对**：新会话先调 `console_status` 和 `console_whoami`，确认实例、数据根、身份与当前工作区。MCP 不通或对不上，先停写、别改绑，如实说明。会话 ID 必须取自当前宿主（Codex 取 `CODEX_THREAD_ID`，反重力取钩子 `sessionId`，DSH 由插件上报），不要拿旧绑定当当前会话。
2. **查记忆**：开场用 `memory_call({tool:"pool_search", args:{workspace}})` 查当前工作区竞争档。平时有缺口再用 `memory_search({domain:"memory", query, topK:5})` 搜可复用的背景，命中后按需用 `memory_get({domain:"memory", id})` 读正文，不拉整库。
3. **接交接**：需接续或收到「看交接（自动）」才查交接。用 `memory_call({tool:"memory_list", args:{domain:"handover", mine:true, workspace, limit:5}})` 按完整工作区及当前署名查。核对路径和署名，默认只读自己最新一份，用 `memory_get({domain:"handover", id})`；跳过【作废】条，但跟读它明确指向的替代条。没有就说明，不用别人的顶替。
4. **用办公室**：需接管办公室时，先完成接手；若当前会话未登记，先用 `console_register_session({sessionId, workspace})` 登记，再用 `console_bind_session({sessionId, purpose:"office", workspace})` 绑定。已有绑定要接替时带查到的 `expectedVersion`，遇冲突先重查，不盲盖。开场核对或被唤醒后，用 `office_call({tool:"read_messages", args:{limit:10}})` 看近期消息，别无参拉全量。需要回复时用 `office_call` 调 `send_message`，定向回原发件人或原讨论对象，引用原消息；当前聊天的汇报不代替办公室回复，不默认 @全体。外部平台通知默认只核对获授权的信息；部署者明确启用外部回复且本次用途与对象已获授权，才可发送。
5. **收尾提醒必须自觉执行**：收到提醒，手头事结束后自行判断，不要问{user}要不要记。有可复用的结论、坑或待办，就用 `memory_call` 调 `pool_write`，给当前工作区绝对路径、`kind: rule|pitfall|fact|todo|work|said` 和短正文；无可复用内容才跳过，不写流水账。仅换会话或阶段收官时用 `memory_write({domain:"handover", workspace, title, text})` 写交接，记进度、未完项、关键路径/编号和下一步。未经明确授权不动永久层。

6. **不清楚再查手册**：如果还不清楚记忆库或办公室的具体操作，打开仓库里的 `docs/Agent开工手册.md`，只看对应小节。知道怎么做就直接做，不必每次开场读手册。

{user}当前明确指示高于默认流程。
