【维护任务 · 竞争档消化】
任务 {{taskId}}｜候选 {{total}} 条｜本机记忆库 {{memoryBase}}｜身份 {{agentId}}

1. 用自己的 `x-mem3-agent` 领取任务，保留返回的 `token`，必要时先续租。
2. 只读当前任务列出的候选，明确记忆域，用 `noheat=1`；记录正文的当前版本。不能读则不要猜。
3. 把同工作区、同可见范围的同类原料归组，决定 `keep`：`event` 提炼成静态经验，`rule` 提炼成长期规则，`garbage` 仅归档重复原料。不同范围不混组，不扩大可见性、不改原文或物理删除。写入组需给标题、正文、已有类目。
4. 提交 `{"token":"<领取凭据>","result":{"groups":[{"keep":"event","items":[{"id":42,"version":1}],"title":"示例","body":"提炼结果","category":"现有类目"}]}}`。示例编号不要照抄。
5. 调 `POST {{memoryBase}}/tasks/{{taskId}}/apply`，成功即结束，并用 `writtenIds` 查回新内容。收到 `stale` 时整批未落库；重新读正文、复核后，带原领取凭据和完整修订 `result` 重试。失败不要报完成或用 `complete` 跳过。此任务不发送外部通知。
