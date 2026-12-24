# 情绪按 agent 隔离（这一轮新增，前端要用）

> **历史资料：**保留重构前的设计、实验和接口记录。里面的路径、命令和验收结果不是 Rust 版用法。当前请看[公开指南](../guide/advanced/deploy.md)。

基线 `ce03e99` 之后。这一节只说**前端要跟着改的**。设计依据是架构 §6「情绪采用各自的状态」。

---

## 一、情绪现在**每个 agent 一个库文件**

`<数据根>/emotion/<agentId>.db`。原来四张表（`emo2_rounds` / `emo2_mood` / `emo2_relation` / `emo2_episodes`）
全在主库 `mem.db` 里、所有人共用一份；现在一人一份，**主库里这几张表彻底没有了**。

对你意味着：**任何读取情绪的接口都必须带"看谁的"**，没有隐含的默认人。

---

## 二、接口变化（三个）

### `GET /emotion2/state?agent=<id>`

- 身份来源：请求头 `x-mem3-agent`（= 看自己的），或 `?agent=`（= 看别人的，**要内部凭条**）
- 新回执顶格多了 `agentId`
- **没有情绪记录的 agent 回空状态，不是 404，也不是报错**：

```json
{
  "ok": true,
  "agentId": "codex",
  "empty": true,
  "mood": null,
  "relation": null,
  "episodes": { "items": [], "empty": true },
  "userEpisodes": { "items": [], "empty": true },
  "labels": [],
  "intensity": 0,
  "note": "这个 agent 还没有任何情绪记录（没有库文件，不是读不到）"
}
```

空状态请显示成「暂无情绪记录」——这正是你那个 `EmotionPage` 里已有的 `IsEmptyState` 分支，
可以把页面顶上那句「待 Batch 2 多 Agent 情绪隔离接口」去掉了。

### `POST /emotion2/round`（这是插件上报用的，前端一般不调）

- 身份**只认请求头** `x-mem3-agent`；**不接受 body 里的 `agentId`**（谁都能往别人账上写的口子不能开）
- 回执多了 `agentId`
- 不带身份 ⇒ `400 {code:"no-identity"}`；`?agent=` 管别人 ⇒ 要凭条，否则 `403 {code:"internal-token-required"}`

### `GET /emotion2/agents`（新接口，给下拉框用）

```json
{
  "ok": true,
  "default": "unclaimed",
  "agents": [
    { "agentId": "the-coding-assistant", "db": "…/emotion/the-coding-assistant.db",
      "rounds": 128, "episodes": 6, "lastAt": 1794937336695 }
  ]
}
```

- 只列**真有记录**的（有库文件才算），按 `lastAt` 倒序
- `lastAt` 为 `null` = 建了库但一条都没写过
- ⚠️ 这个清单**不包含**"从没上报过情绪的 agent"。要不要在下拉框里显示它们，
  请拿 `/agents`（控制面那份，谁有永久层）跟这份做并集 —— 空状态的判据在 `empty` 上，别靠"清单里没有"来判。

---

## 三、一个具体的坑：别拿 `agentId` 当唯一键去缓存

三个接口的身份**都可能不是同一个人**：`/emotion2/state?agent=A` 是管理员在看 A，
而 `x-mem3-agent` 头里可能是 B。前端要缓存的话，**按 `agentId` 缓存，不要按"当前登录的我"缓存**
（否则 A、B 轮流看会互相刷错，而且看起来只是"数据偶尔不对"）。

---

## 四、还没做的（别在界面上先做出来）

**4.0 的宿主插件目前不上报情绪轮次。** 3.0 的插件有那个钩子（`emotion2Hook`），
4.0 的 `host/plugin/lib/index.js` 里还没有 —— 所以现在除了测试写的假数据，
真 agent 的情绪是**空的**。这一条要等插件侧补上报，别先做"实时情绪曲线"之类的展示。

---

## 五、验收

`node tools/run-all.mjs` → **27/27**。本轮新增一套：

- `tools/smoke-emotion-isolation.mjs` —— 情绪按 agent 隔离（22 条断言）

反向验证过：把落点退回主库（不隔离）⇒ 该套 **14/22**（红 8 条），还原 ⇒ **22/22**。
