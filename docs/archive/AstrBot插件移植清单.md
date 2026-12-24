# AstrBot 插件市场能力参考清单

从 [AstrBot 官方插件市场](https://github.com/AstrBotDevs/AstrBot_Plugins_Collection)（1332 个插件）里筛出的功能参考，用于确定 B 站模块需要覆盖哪些能力。

**说明**：本项目的 B 站模块是独立实现，直接调 B 站公开接口，未引入 AstrBot 运行时，也未复制下列任何插件的源码。这份清单记录的是「有哪些能力值得做」，不是代码来源。

---

## 一、接入原则（先对齐，不踩坑）

1. **只拆核心逻辑，不搬 AstrBot 运行时**：剥掉 `astrbot.api` 事件壳子和自动定时刷屏逻辑（仅保留主动调用，别做成一开机自己乱刷的网瘾机）。
2. **旁路隔离**：独立模块 + 凭证/缓存放 `<DataRoot>/<模块名>/`（如 `<DataRoot>/bilibili/`），不改 `backend/office/` 核心链路，不把 Cookie/密钥写进仓库。
3. **默认只读 + 防风控**：共用一个号时默认只开“刷推荐、热榜、搜索、看详情/评论/缓存看片”；点赞、收藏、发评论等写操作先锁住。
4. **双档输出（给纯文本/看图 vs 给多模态）**：
   - 常规档：返回标题、简介、字幕、评论区、关键帧/图片路径（维护 Agent、Codex 用）。
   - 原片档：支持把短视频/音频流落盘到临时缓存目录并返回本地路径，前端 Agent 直接 `read_file` 看完整音画（带自动清理，别爆盘）。

---

## 二、B 站核心能力

| 插件 | 仓库 | 对应能力 |
|---|---|---|
| `astrbot-plugin-biliread` | https://github.com/SodaCodeSave/astrbot_plugin_biliread | B 站视频详情、CC 字幕、评论与 LLM Tool 接口设计 |
| `astrbot_plugin_link_resolver` | https://github.com/vacacia/astrbot_plugin_link_resolver | B 站 / 抖音 / 小红书无水印视频与图文解析 |
| `astrbot_plugin_yt-dlp` | https://github.com/204343414/astrbot_plugin_yt-dlp | 基于本地 `yt-dlp` 拉取 B 站/油管视频与音频流（给 前端 Agent 直看原片用） |
| `astrbot-plugin-BiliCookie-monitor` | https://github.com/fimore/astrbot_plugin_bili_cookie_monitor | B 站 Cookie 有效性检测，失效时主动提醒用户重新扫码 |
| `astrbot-plugin-listen-music` | https://github.com/57Darling02/astrbot_plugin_listen_music | B 站单源搜歌与音频下载 |

---

## 三、扩展能力：X / 热榜 / 找灵感

| 插件 | 仓库 | 对应能力 |
|---|---|---|
| `astrbot_plugin_nitter_tweets` | https://github.com/shitianyaa/astrbot_plugin_nitter_tweets | 基于 Nitter 镜像抓 X/Twitter 公开推文与媒体图（免 X 官方贵 API） |
| `astrbot_plugin_twitter` | https://github.com/Ars1027/astrbot_plugin_twitter | 同上，多源 Nitter 镜像与推文解析参考 |
| `astrbot-plugin-dailyhub` | https://github.com/AMag1c/astrbot_plugin_dailyhub | 60 秒读世界 / AI 日报 / B 站 / 微博 / 抖音 / 小红书热榜聚合 |
| `astrbot-plugin-daily-ai-news` | https://github.com/xxofficial/astrbot_plugin_daily_ai_news | 橘鸦 AI 日报订阅与摘要 |
| `astrbot-plugin-get-px` | https://github.com/shitianyaa/astrbot_plugin_get_px | Pixiv 搜图（找设计/美术参考用，保留标签过滤） |
| `astrbot-plugin-steam-price-heybox` | https://github.com/penguin-madagascar/astrbot_plugin_steam_price_heybox | 小黑盒查 Steam 史低与跨区价格（无需 API Key） |
| `astrbot-plugin-epic-freegame` | https://github.com/xiaoruange39/astrbot_plugin_epic_freegame | Epic 每周免费游戏查询 |
