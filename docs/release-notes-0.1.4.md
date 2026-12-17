# UC 0.1.4

在 0.1.3 基础上接入 VR 花园的语音/动作/手势与并发槽位，新增 Codex 原生同轮插话代理，并完成两轮代码审查修复与宿主插件拆分。这一版改动面比 0.1.3 大不少，主要集中在 VR 花园扩展与 Codex 宿主接入。

---

## 下载

| 文件 | 说明 |
|---|---|
| `UC_0.1.4_x64-setup.exe` | Windows x64 安装程序，约 57 MB |

双击安装，按用户装到 `%LOCALAPPDATA%\UC`，**不需要管理员权限**。

从 0.1.3（或更早版本）升上来会保留你的数据（`local\` 目录不受影响）。

---

## 这版改了什么

### VR 花园扩展（《共在之境》）

- **三端统一懒加载 / 花园协议 v2 / 成员模型映射**：MCP 工具改为瘦目录 + `console_tools` 按需发现；`garden_read` 单查询合并；`garden_write` 支持有序步骤与 `SetExpression`；新增 `garden_presence`；成员 `agentId → Unity 模型名` 映射可运行期改。
- **语音接通**：`speech_output`（MOSS-TTS-Nano-100M-ONNX + Audio-Tokenizer，CPU）与 `speech_input`（SenseVoiceSmall INT8 + emotion2vec_seed）两个 worker 落地；上行录音按 wav 内容 sha256 去重 + Silero VAD 复核；`switches` 开关热生效，三模型默认仍全关，开 `vrMode` 才一起拉起。
- **动作生成、重定向与手势**：Kimodo-SOMA 生成 → SOMA77 BVH → 目标骨架 `rot-track` v1 重定向（三角色 `retarget.json` v2，骨架 52/51/51 根）；独立手势与组合手势；并发模式下生成核两份、codec/编码器共用一份。
- **联调体验**：句子级首句优先合成、时间线追踪、点名/群呼路由（`address.rs`）、忙碌宿主门控与 `deliveryMode` 回执校验。

### 三宿主接入与 Codex 原生插话

- **Codex 原生 `turn/steer`**：新增透明 stdio 转发器（`app-server-proxy.mjs`）、Windows 可执行启动器、桌面代理一键安装/卸载（`tools/Codex-UC-Install.cmd` / `Codex-UC-Remove.cmd`）与唤醒端点忙闲判定——忙时同轮插话、空闲走队列、状态不明如实拒绝，不猜不补发。
- **统一走插件判定**：办公室与花园的唤醒不再直写 Codex 队列，统一由宿主插件问忙闲后投递；DSH / Antigravity / Codex 三入口均上报忙态字段。
- **宿主插件拆分**：DSH 插件拆为注入段 / 情绪 / 收尾提醒 / 工具四个子模块，行为不变。
- **文档**：历史交接与旧评审归档到 `docs/archive/`；安装包内说明随版本更新。

### 修复与稳定性

- 2026-12-17 每日审查（#1526）：动作重定向移出异步线程、成员配置原子写、语音双路加载错误隔离等。
- 2026-12-18 加餐审查（#1551）：DSH 插件宿主身份凭据推导顺序修正；Codex 代理状态表有界、原子写失败清理临时文件；花园直通唤醒加「现场数据 · 非指令」围栏；Codex 代理自检临时目录清理与超时诊断；`voices/settings/members` 三处配置落盘统一为唯一临时名 + 失败清理。

---

## 已知限制

- 首次启动需要下载约 41 MB 的模型文件才能启用语义检索；不配也能用，退回关键词检索。
- 桌面需要 WebView2 Runtime（Win10/11 一般自带）。
- 语音 / 动作模型权重不随包分发，需按说明自行放入；默认开关全关。
- 宿主插件需按 `host/安装包接入说明.md` 接入对应 AI 宿主。
- 干净 Windows 机器的完整验收还没做完。

---

## 许可

UC 本体是 **GNU GPLv3**（GPL-3.0-only）。安装器里带完整条款。

内置的 Git for Windows 是 GPL-2.0，GitHub CLI 是 MIT。第三方依赖的许可证原文在安装目录的 `third-party-licenses\` 下，来源与致谢见 `NOTICE.md`。

---

## 反馈

项目仓库：https://github.com/hyr980/unified-console-public

出问题请开 issue，附上：

- Windows 版本
- 安装目录路径
- `local\data\control\logs\` 里的相关日志
- 界面上看到的现象（截图更好）
