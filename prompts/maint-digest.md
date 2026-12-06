【维护任务 · 竞争档提炼整理（digest）｜完全自主闭环】
任务 ID：{{taskId}}｜候选条数：{{total}}｜后端：{{memoryBase}}｜身份头：x-mem3-agent: {{agentId}}

**自主执行原则**：本任务全程自主完成（不限定宿主或 Agent 身份），**不要询问{user}、不要等待人工审核、不要向任何人发消息求确认或催看**；所有归属判断与落库收官均由你独立完成。

### 执行步骤（严格按顺序）
1. **领取任务**：`POST {{memoryBase}}/tasks/{{taskId}}/claim`（请求头带 `x-mem3-agent: {{agentId}}`），保存返回的 `token`（租约 120 分钟，超时前可 `POST {{memoryBase}}/tasks/{{taskId}}/renew` 续租）。
2. **读候选正文**：`GET {{memoryBase}}/tasks/{{taskId}}` 拿候选列表，逐条 `GET {{memoryBase}}/get?id=<id>&noheat=1` 读取（**一律带 `noheat=1`**，避免污染使用热度）。如需落盘临时取料草稿或 `submit` 请求体 JSON，可直接写在当前维护工作区目录内，任务结束后顺手删除临时文件。
3. **聚类提炼与自主判归属**：按工作区和主题归并同类原料，自主决定每组的最终去向（`keep`）：
   - `rule`（进永久层 · 宁缺毋滥）：跨多轮反复验证、必须每轮常驻的行为准则、偏好或踩坑硬红线。**自主判断归属**：
     - 明显属于某一位特定 Agent 的专属习惯、职责或约束（结合源条目的 `author_id` 与语境判断）→ 指定对应 `agentKey` 落入该 Agent 永久层；
     - 属于全体 Agent 通用的底盘规范或关于{user}的共享事实 → 不绑单一 `agentKey`，落入共享永久层。
   - `event`（进静态记忆 · 主力去向）：具体项目进展结论、根因排查、接口约定、踩坑与决策 → 提炼成清晰标题（≤120 字）与精炼正文，落入静态层热区（`tier=hot`），源条目自动标 `superseded`。
   - `garbage`（归档留痕 · 克制使用）：纯重复段落、无结论的临时过程碎片 → 标 `archived`；拿不准时宁可并入 `event`，绝不误埋有价值经验。
4. **提交结果**：`POST {{memoryBase}}/tasks/{{taskId}}/submit`，外层 JSON 必须满足 `{"token":"<claim token>","result":{...}}`（`token` 与 `result` 平级）。
5. **落库并自行收官**：
   - 先 `POST {{memoryBase}}/tasks/{{taskId}}/apply` 校验落库；
   - 确认回执正常后，直接 `POST {{memoryBase}}/tasks/{{taskId}}/complete`（body 传 `{}`，**不传 `notifyAgents`**，不发审核打扰），清理临时文件后本轮直接结束。

### 硬红线
- 读正文**一律带 `noheat=1`**；**严禁触碰静态层已有成品**（那是做梦任务的范围）；严禁物理删除任何源条目。
- 严禁在 `apply` 成功前调用 `complete`；不编造源条目中不存在的事实。
