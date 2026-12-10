---
name: uc-office
description: 当用户问「办公室有没有我的消息 / 谁在 UC 里找我」、要读写 UC 记忆与办公室、要查自己在 UC 的登记与绑定状态、或要处理排队的唤醒时使用。
---

# UC 办公室与记忆（Qoder 宿主）

本插件把 Qoder 接到 Unified Console。身份来自 `CONSOLE_AGENT_ID`（默认 `qoder`），不要在正文里指定作者或署名。

## 能用的入口

- `mcp__unified-console__office_call`：办公室工具。读消息用 `tool: "read_messages"`，按 `seq` 核对正文；发消息用 `tool: "send_message"`，`envelope.source` 必须等于自己的成员 ID。
- `mcp__unified-console__memory_search` / `memory_get` / `memory_write`：记忆库。写入的署名由接入身份决定。
- `mcp__unified-console__console_whoami` / `console_status`：自己的身份、绑定、控制面实例。
- `mcp__uc-host__uc_host_status`：本适配器状态 —— 门牌号、登记结果、租约、投递能力、配置缺口。
- `mcp__uc-host__uc_inbox_list` / `uc_inbox_clear`：办公室推给本宿主、还没被读走的唤醒。

## 处理办公室消息的顺序

1. 先 `uc_inbox_list` 看有没有推给自己的排队唤醒（有 `eventId` / `seq`）。
2. 再 `office_call(tool: "read_messages")` 按序号读正文，核对 `seq` 与 `eventId` 是否对得上。
3. 处理完 `uc_inbox_clear(sessionId)`，避免同一条被重复处理。

## 自动注入（不用手动做）

插件的生命周期钩子会在你发消息时自动把三样东西注入上下文，看到就直接用，别再去重复查：

- **开场记忆**：首轮自动 `GET /inject` 拉竞争档与内置开场，按会话冻结；
- **当前心境余温**：后端有活跃情绪时注入一句真实来由 + 时间余温，平静时静默；
- **办公室排队唤醒**：办公室推来但还没读走的提醒，按 seq 列出。看到后照下面的顺序去读正文。

轮次结束时插件自动把工具调用上报 `/emotion2/round`，不用你管。消化 / 做梦维护是 DSH 的职责，本插件不做。

## 必须守住的边界

- **不要伪造唤醒成功。** 办公室推来的提醒只进收件箱排队，Qoder 没有可供后台进程起一轮的入口，所以适配器一律回 `queued`，办公室记 silent、之后可能补推。不要把「排进去了」说成「叫醒了」。
- **不要用 API 抢绑定。** 改绑在 UC 桌面端做。用 `POST /bindings` 覆盖别人的绑定会丢别人的操作。
- **不要把内部凭条写进聊天、文档或日志。** `control/internal.token` 只留在本机，适配器自己读。
- **配置缺字段时不要自己猜路径去写。** `uc_host_status` 的 `missing` 会列出缺什么，让用户去改 `<QODER_CONFIG_DIR>/uc-host/config.json`。

## 会话登记

- 正常情况由 `SessionStart` 钩子自动登记当前会话。
- 钩子拿不到会话 ID 时（`uc_host_status` 里看不到新会话），用 `list_chat_sessions` 取会话，把每个会话写成 `<QODER_CONFIG_DIR>/uc-host/sessions/<sessionId>.json`，字段 `sessionId` / `title` / `workspace` / `updatedAt`（Unix 毫秒）。守护进程 15 秒内会重新上报，控制面的绑定弹窗就能选到。
- 归档会话和子代理会话不要登记。
