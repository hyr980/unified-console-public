【维护任务 · 静态层做梦回看（dream）｜完全自主闭环】
任务 ID：{{taskId}}｜候选条数：{{total}}｜后端：{{memoryBase}}｜身份头：x-mem3-agent: {{agentId}}

**自主执行原则**：本任务全程自主完成（不限定宿主或 Agent 身份），**不要询问{user}、不要等待确认、不要对外发消息求审**；做完自己落地、自己收尾，直接结束本轮。
（本桶全是静态层成品仓，「不许碰静态层」是消化规矩，在这里不适用。）

### 执行步骤（严格按顺序）
1. **领取任务**：`POST {{memoryBase}}/tasks/{{taskId}}/claim`（请求头带 `x-mem3-agent: {{agentId}}`），保存返回的 `token`（租约 30 分钟，必要时 `POST {{memoryBase}}/tasks/{{taskId}}/renew` 续租）。
2. **读候选正文**：`GET {{memoryBase}}/tasks/{{taskId}}` 拿候选列表，逐条 `GET {{memoryBase}}/get?id=<id>&domain=memory&agent={{agentId}}&noheat=1` 读取（**一律带 `noheat=1`**）。如需落盘临时笔记或 `submit` 请求体 JSON，可直接写在当前维护工作区目录内，任务结束后顺手删除临时文件。
3. **逐条自主判定**：只回答一个问题——**这条当初记下的知识，现在还有用吗？** 每条必须从以下 5 个受控词中选一（严禁自创词），并写清 `reason` 与 `evidence`（未实测核对须明说「未复测」）：
   - `revive`：正在推进或高频复用 + 原文路径/命令/判据仍可执行 + 忘了会白掉时间（三者全满足才判）→ 开 7 天检索回升窗口。
   - `keep`：内容依然成立，但无需近期置顶 → 刷新 `verified_at`。
   - `rewrite`：事实/路径/口径已失真 → 记录待改写清单（本次不直接改正文）。
   - `merge`：与另一条重复，**必须填非空 `mergeWith: [<id>]`** → 记录待合并清单。
   - `archive`：一次性过期过程或目标已整删且无通用手法 → 标为建议归档（只是"久没看"不算归档理由）。
4. **提交结果**：`POST {{memoryBase}}/tasks/{{taskId}}/submit`，外层必须 `{"token":"<claim token>","result":{"kind":"dream","reviewedBy":"{{agentId}}","items":[{"id":1,"version":1,"verdict":"keep","reason":"...","evidence":"..."}]}}`（`token` 与 `result` 平级，同 `id` 不可重复）。
5. **落库并自行收官**：
   - 调 `POST {{memoryBase}}/tasks/{{taskId}}/apply`。成功即为完成，不再调用 complete。
   - 若返回 stale，整批未写入。重读正文并按现状重新判断，再用 `{token,result}` 带完整修订结果重新 apply，不可只改版本数字。
   - `apply` 返回里的 `deferred` 是被记进待办清单的条数（rewrite/merge/archive），这是正常结果，不是失败；`deferredCleared` 是本次顺手清掉的已失效待办数（条目被改过、归档或删除了）。

### 待办清单（rewrite / merge 的下场）
- `apply` 只把 `rewrite` / `merge` / `archive` 记进 `dream_pending` 待办清单，**本任务不改正文**。待办是给后续处理留的线索，不是自动会有人来办。
- 清单在 `GET {{memoryBase}}/dream/pending`（只读）。条目处理后版本会变（`/edit` 每次 +1），届时该条的旧待办就失效；**`/edit` 改静态层条目时会立即清掉已失效的待办**，调度 tick（每小时）与下一次 `dream` 的 `apply` 也会顺手清（被改过、归档/作废、或已不存在），`apply` 返回的 `deferredCleared` 就是这个数。
- **只要待办的版本没变，这条就不会再被抽进做梦候选**（抽样时已排除），所以同一个结论不会被反复判；版本一变，旧的待办失效，这条才重新进入候选。
- 真要消掉待办，得有人按 `reason` 去 `/edit` 改正文（`expectedVersion` 带当前版本）、做合并或归档；这不是做梦任务本身的活。若你被另行指派处理待办，改前先重读正文，改后回读核对。

### 硬红线
- **严禁修改正文一个字**、严禁改 `tier / inject_kind / pinned`、严禁自行物理删除。
- 读正文**一律带 `noheat=1`**；未实际落库不得声称完成。
