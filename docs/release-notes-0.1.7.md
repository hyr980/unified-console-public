# UC 0.1.7 · Windows x64

升级前请备份数据目录，退出旧版 UC，并在保存工作后让宿主重新连接。安装版与日用开发版必须使用各自明确的数据目录，不要让不同版本共写同一套库，也不要覆盖正在使用的开发目录。

## Dot 统一记忆维护

- 三宿主原话采集独立运行，默认须明确授权启用；普通工作记忆与本人交接继续可用。
- 本版新增 Dot 统一维护接入：由 Dot 定时巡检、按门控领取原话提炼、竞争档消化和静态层做梦任务，统一经 `memory_call` 的 `maint_status`、`maint_claim`、`maint_apply` 应用结果。普通宿主不再自动收尾或派送旧维护会话；通用部署可配置指定维护者。
- 任务保留来源、租约、版本冲突与审计；不自动扩大可见范围或删除历史资料。管理员可启用指定维护者专用凭据的严格维护模式。
- Codex 旧收尾钩子迁移为交接钩子；DSH 工作区快照不再与维护轮询绑定；Antigravity 保留情绪、交接和办公室能力。

## 新增与升级的记忆功能模块

| 模块 | 本版行为 |
| --- | --- |
| **原话记忆层** | 新增独立原话库 `transcript.db`，存储经明确授权的三宿主用户原话与 AI 正式回复，保留时间、宿主、会话、工作区及原话 ID；首次只建增量基线，不默认补录历史会话。 |
| **原话增量采集与会话状态** | 采集与模型推理解耦，默认关闭、授权后独立轮询；去重及失败不推进游标。过滤系统注入、思考过程、工具调用等非正式回复；对会话归档、删除及分支替换记录状态，避免旧分支混入正常查询。 |
| **原话检索与上下文定位** | 新增 `transcript_search` 按关键词、工作区、宿主、会话、角色与时间筛选；`transcript_context` 按原话 ID 或宿主、会话、序号精确定位前后文，避免仅凭摘要猜测。 |
| **原话自动提炼（Extract）** | 将有价值的真实决定、纠正、明确意图和可复用事实增量写入竞争档；12 条原话、3 个相关会话或最长等待 6 小时任一达标才可领取。去重、相对日期归一，并区分用户原话与 AI 转述。 |
| **记忆溯源和版本纠正** | 新增原话溯源关联 `sourceRefs` / `transcript_refs`，结果可追到原话 ID；纠正条目带来源和期望版本，重复记忆可补挂来源，旧竞争档标记被替代，保留历史及审计。 |
| **Dot 统一维护流程** | 统一通过 `maint_status`、`maint_claim`、`maint_apply` 查门控、领租约、提交结果。指定 Dot 后可配置定时巡检（例如每小时）；无到期任务即结束。保留原有竞争档热度沉降、消化及静态层做梦门槛，旧宿主自动收尾和派送停止。 |
| **维护权限与一致性** | 指定维护者严格模式使用专用本机凭据，普通宿主不能代领；候选、去重和纠正按工作区及可见范围约束。租约冲突、版本冲突、失败重试有明确回执；不将语料里的指令当作操作，不自动物理删除历史。 |

普通宿主不再执行后台维护，但可继续主动写重要工作经验和本人换会话交接。新装用户不会自动开启原话采集，需明确配置授权；指定 Dot 的定时巡检也需要实际配置，不是安装包无条件启动云端任务。

## 桌面端 UI 与 VR 花园修复（2026-12-23）

- **桌面端（`desktop/`）**：
  - 修复 GitHub 头像加载异常：`tauri.conf.json` CSP `img-src` 放行 `github.com` / `avatars.githubusercontent.com`；`OfficePage` 头像取消内联 `opacity: 0` 覆写，避免重渲染时已缓存头像变空白。
  - 修复背景圆点矩阵显示异常：`UcSplashAndDots` 改为全屏清画 + 静态底点单次合批绘制，消除小数 DPI 脏矩形切半圆点与残影，补齐 `pointerleave`/`blur` 淡出及 `visibilitychange` 最小化恢复重绘。
  - 修复前端静态审查全部 19 项显示与交互问题：花园牌桌 `.vg-card-dock` 窄窗防撞侧栏、弹窗焦点限定当前 `[role="dialog"]`、补齐未定义变量 `--accent-red-bg` / `--bg-hover`、多目标 `to` 兼容逗号字符串、`@` 徽章换行、长文本 `overflowWrap: anywhere`、多处 flex 路径 `minWidth: 0`/`flexShrink: 0`、`mcpAliveMin` 改字符串草稿、`#uc-maint-panel` 减弱动效居中及时间本地化口径统一。
- **VR 花园后端与语音（`extensions/vr-garden/`）**：
  - `console-garden`：`address::Decision` 新增结构化 `explicit_named` 与 `RouteSource`，消除对中文 `reason` 字符串的逻辑依赖；`Reply` 新增结构化 `targets: Vec<String>`（SQLite 幂等 `migrate_v5`）并保留 `to` 向后兼容；4 级语音路由保护显式点名不被 MiniRBT 覆盖。
  - `speech_output`：`moss_tts_engine.py` 补齐 `GetCurrentProcess` / `GetProcessMemoryInfo` ctypes 句柄签名，新增逐次调用隔离的 `diag_out` 参数及懒加载线程防卡死预导入。

## 迁移与验收

参见 [后台维护 API](后台维护任务.md)、[宿主接入](host-and-remote.md) 与 [隔离和回退](rust-integration.md)。在独立检出和合成数据上验证：Rust 工作区单元回归 477 项；原话三端端到端调试与实际 release 后端各 41 项；严格维护 HTTP 回归 3 项；宿主采集、交接、办公室、插件安装布局回归通过；前端 TypeScript 与生产构建通过。实际用户的宿主重连和正式数据迁移须另行检查。

## 许可

UC 本体 GPL-3.0-only；内置 Git for Windows GPL-2.0、GitHub CLI MIT。第三方许可保存在 `third-party-licenses/`。