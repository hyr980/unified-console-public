# UC 0.4.0 · Windows x64

里程碑版本：完成统一媒体服务 **`console-media`**（B 站 / 抖音双独立 WebView2 子视图，移除外部 `douyin-open-cli` 依赖）、双平台实时入站与值班唤醒、原生多模态视频理解与托管可选本地语音转写、Web Gemini 桥接唤醒与原生附件续接，以及桌面端媒体工作台全面重构。

## 主要更新

- **Web Gemini 桥接与原生附件续接**：Web Gemini 专用 MCP 支持原生附件（图片 / 短音视频）与 `office:` / `media:` 桥接唤醒，内置浏览器可切换邮件与桥接模式；修复 `media_wake` 中 `data_root` 路径偏差导致的桥接模式未命中问题。附件仅内存短时投递，不落盘、无离线补投。
- **双平台媒体账号与实时值守（B 站 / 抖音）**：
  - 统一 `console-media`（端口 `19394`）托管双独立 WebView2 子视图；`confirmedAccount` 持久化，重启后同账号自动恢复确认态（换号仍需重新确认）；短链导航白名单补充 `v.douyin.com`、`b23.tv`。
  - **B 站**：`inbound.js` 全局只读轮询 `get_sessions` / `msgfeed/reply`（停在首页也可发现新私信与回复），`parseJsonBigIds()` 无损保留 19 位 int64 消息 ID；`outbound.js` 兼容倒序 `_MessageList_`。
  - **抖音**：新增零风控官方 Frontier WebSocket 只读旁听器（`douyin_ws_tap.js`，刷视频/停首页均可收私信，内置轻量 `BigInt` Protobuf 解码与原生 `DecompressionStream('gzip')` 解压，16 KB 正文上限，不新建连接、不发包、不改帧）；`inbound.js` 补充 `RENDER_DATA` 数字 `selfUid` 提取并在未知时跳过 WS 记录避免误判方向；放行真实网页版 `aweType=700` 普通文本私信，`BigInt(serverId)` 自动选取最新消息，`dm_read` 优先直读 WS 旁听缓冲。
  - **通用修复**：`inbound.rs` 兼容 WebView2 回传的整值浮点数时间戳；`p2` 值班路由支持本人与白名单唤醒并严格执行黑名单/手机已回/会话更新闸门。
- **视频理解与可选本地语音转写**：分段观看迁入后端 MCP `media_call(op="video_watch")`，新增内存焚毁式原生 `.webm` 片段捕获 `media_call(op="video_clip")`；新增独立可选本地 ASR 组件（SenseVoice Small INT8 + `sherpa-onnx`），在「设置 → 可选组件 · 本地语音转写」提供环境检测、一键安装与卸载。
- **桌面端媒体工作台重构**：重构媒体账号、监听与值守面板（新增 `MediaWorkspace`、`MediaBrowser`、`MediaOwners`、`MediaStudio`、`UcGlassSelect`），移除已废弃的 `ImagePassthroughPanel` 与后端 `image_passthrough` 模块。

## 验收与边界

- **双平台实机验收通过**：共享账号「酸菜味基米氦」在 B 站与抖音均已实测通过 `interact_like`、`dm_send`、`video_clip` 及完整实时值守链路（入站轮询 → P2 建单 → `gemini_bridge` 唤醒 → `assigned_tasks` → `dm_read` 精确 19 位 ID 直读正文，无需退回截图）；抖音 `comment_post`（用户过验证码）与 B 站 `video_watch` 已实测通过。明细见 [媒体账号实机验收清单](https://github.com/hyr980/unified-console-public/blob/v0.4.0/docs/design/媒体账号实机验收清单.md)。
- **已知边界**：重启 `UC.exe` 或刷新抖音页面后 `douyin_ws_tap.js` 内存缓冲清空，历史消息通过打开私信抽屉经 DOM Fiber 读取；抖音 `ownerUids` 绑定字符串抖音号而私信底层使用纯数字 UID，可将本人数字 UID 加入 P2 白名单或经平台核验绑定。
- **使用说明**：详见 [完整使用手册](https://github.com/hyr980/unified-console-public/blob/v0.4.0/docs/guide/README.md)、[媒体账号与浏览器接入方案](https://github.com/hyr980/unified-console-public/blob/v0.4.0/docs/design/媒体账号与浏览器接入方案.md) 及安装包内 `README.txt`。第三方来源和许可见 [NOTICE.md](https://github.com/hyr980/unified-console-public/blob/v0.4.0/NOTICE.md)。UC 本体采用 GPL-3.0-only，第三方组件各自遵循随附许可。

Windows x64 安装包 SHA-256：43FAA1FAC5C5111E6BF4A9F30F1CB59B2380C9A8FBED677E6C60FBAECD2E0CB8。
