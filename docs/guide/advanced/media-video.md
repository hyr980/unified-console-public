# B 站与抖音视频观看指南

本文对应 `main`。`video_storyboard` 和 `video_watch` 的拼图选项在 v0.5.0 发布后加入。旧版可用 `video_watch` 逐段取帧。

在 UC 桌面端登录对应平台，确认账号，给调用成员授予 `page_control`，再打开目标作品。先用 `media_ops` 检查该平台的 `available` 和 `unavailableReasons`。调用时把示例作品 ID 换成当前页面的 ID。抖音用字符串 `itemId`，B 站用 `bvid`，分 P 视频可另传 `page`。

| 想看什么 | 操作 | 返回内容 |
|---|---|---|
| 快速了解全片或定位某段 | `video_storyboard` | 一张带时间戳的 PNG 分镜图和采样时间 |
| 跟着当前播放进度看 | `video_watch` | 分段画面及可选的本地语音转录 |
| 听原声、看连续动作 | `video_clip` | 短时 WebM 片段，需要宿主支持读取 |
| 只看某一刻 | `video_seek` 后调用 `current_frame` | 跳转后的单帧画面 |

## 按时间范围取分镜

以下示例使用折叠工具入口，在第 10 至 70 秒之间取 9 帧。省略两个时间参数可预览全片。

```js
console_tools({action: "call", name: "media_ops", args: {platform: "douyin"}})
console_tools({action: "call", name: "media_call", args: {
  platform: "douyin", op: "video_storyboard",
  args: {itemId: "7123456789012345678", startSec: 10, endSec: 70, frames: 9}
}})
```

- `frames` 为 4–16，默认 9。`maxWidth` 为 640–1600，默认 1280。
- `startSec` 和 `endSec` 均以秒计，范围 0–86400。结束时间须晚于开始时间。选择播放器可定位的范围。
- 采样会临时改变播放器进度，结束时尝试恢复原进度和播放状态。按 `data.frameCount` 和 `data.frames[].atSec` 核对实际画面，跳转失败可能导致缺帧。分镜不包含声音。

## 分段观看与原声片段

让目标视频保持播放。以下两个示例分别展示逐段取帧和录制原声片段，按需要选择一个执行。

```js
console_tools({action: "call", name: "media_call", args: {
  platform: "bili", op: "video_watch",
  args: {bvid: "BV1xx411c7mD", segments: 3, seconds: 5, composite: false}
}})
```

`segments` 为 1–6，默认 2。每段 `seconds` 为 2–8，默认 5。`maxWidth` 为 160–1280，默认 480。`includeAudio` 默认开启，未安装本地 ASR 时仍可取帧。多帧默认拼图，单帧或拼图失败时按段返回。读取 `data.composite` 判断实际输出方式。

```js
console_tools({action: "call", name: "media_call", args: {
  platform: "douyin", op: "video_clip",
  args: {itemId: "7123456789012345678", seconds: 6, audioOnly: false}
}})
```

`video_clip` 从当前播放位置录制 2–15 秒，默认 6 秒。`audioOnly: true` 只录音。网页版 Gemini 通过桥接接收附件，本地宿主可在返回的 `data.localTempPath` 读取临时文件，约 5 分钟后自动清理。工具返回文件路径只能证明片段已生成，宿主还需读取文件才能分析内容。

遇到 `wrong-video` 时先核对作品 ID、分 P 和当前播放器。若长片段仍在 10 秒左右超时，请检查桌面端、媒体服务与 MCP 是否都已更新。更多信息见[媒体接入方案](../../design/媒体账号与浏览器接入方案.md)和[实机验收清单](../../design/媒体账号实机验收清单.md)。
