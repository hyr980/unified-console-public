【维护任务 · 静态层做梦回看（dream）｜完全自主闭环】
任务 ID：{{taskId}}｜候选条数：{{total}}｜后端：{{memoryBase}}｜身份头：x-mem3-agent: {{agentId}}

**自主执行原则**：本任务全程自主完成（不限定宿主或 Agent 身份），**不要询问{user}、不要等待确认、不要对外发消息求审**；做完自己落地、自己收尾，直接结束本轮。
（本桶全是静态层成品仓，「不许碰静态层」是消化规矩，在这里不适用。）

### 执行步骤（严格按顺序）
1. **领取任务**：`POST {{memoryBase}}/tasks/{{taskId}}/claim`（请求头带 `x-mem3-agent: {{agentId}}`），保存返回的 `token`（租约 30 分钟，必要时 `POST {{memoryBase}}/tasks/{{taskId}}/renew` 续租）。
2. **读候选正文**：`GET {{memoryBase}}/tasks/{{taskId}}` 拿候选列表，逐条 `GET {{memoryBase}}/get?id=<id>&noheat=1` 读取（**一律带 `noheat=1`**）。如需落盘临时笔记或 `submit` 请求体 JSON，可直接写在当前维护工作区目录内，任务结束后顺手删除临时文件。
3. **逐条自主判定**：只回答一个问题——**这条当初记下的知识，现在还有用吗？** 每条必须从以下 5 个受控词中选一（严禁自创词），并写清 `reason` 与 `evidence`（未实测核对须明说「未复测」）：
   - `revive`：正在推进或高频复用 + 原文路径/命令/判据仍可执行 + 忘了会白掉时间（三者全满足才判）→ 开 7 天检索回升窗口。
   - `keep`：内容依然成立，但无需近期置顶 → 刷新 `verified_at`。
   - `rewrite`：事实/路径/口径已失真 → 记录待改写清单（本次不直接改正文）。
   - `merge`：与另一条重复，**必须填非空 `mergeWith: [<id>]`** → 记录待合并清单。
   - `archive`：一次性过期过程或目标已整删且无通用手法 → 标为建议归档（只是"久没看"不算归档理由）。
4. **提交结果**：`POST {{memoryBase}}/tasks/{{taskId}}/submit`，外层必须 `{"token":"<claim token>","result":{"kind":"dream","reviewedBy":"{{agentId}}","items":[{"id":1,"version":1,"verdict":"keep","reason":"...","evidence":"..."}]}}`（`token` 与 `result` 平级，同 `id` 不可重复）。
5. **落库并自行收官**：
   - 先 `POST {{memoryBase}}/tasks/{{taskId}}/apply` 落库（若某条报 `stale`，重读正文核对：正文未变则带最新 `version` 用完整 `result` 覆盖重 `apply`，正文变了则按新内容重判）；
   - 确认落库后直接 `POST {{memoryBase}}/tasks/{{taskId}}/complete`（body 传 `{}`），清理临时文件后自行收尾结束本轮。

### 硬红线
- **严禁修改正文一个字**、严禁改 `tier / inject_kind / pinned`、严禁自行物理删除。
- 读正文**一律带 `noheat=1`**；严禁在 `apply` 成功前调用 `complete`。
