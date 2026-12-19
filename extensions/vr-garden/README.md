# 《共在之境》VR 花园扩展（`extensions/vr-garden/`）

统一控制台（UC）的可选 DLC 扩展包。未安装时 UC 界面与 MCP 零痕迹；默认不自启动、不占端口；删除整个 `extensions/vr-garden/` 目录即彻底卸载，不影响主仓编译与运行。

完整架构、全部 HTTP 接口、MCP 契约与桌面端交互细则见主仓文档 [VR 花园扩展说明](../../docs/VR花园扩展说明.md)。

## 语音寻址与模型许可

玩家在句首喊成员昵称时，MiniRBT 可根据前 16 个字符和当前成员卡显示名判断在叫谁。换名后无需为每个昵称重新训练。模型只处理玩家语音，角色之间仍按指定 ID 传递消息。仅唤醒明确点名且可听的成员。重名不选，空目标不回退。模型不可用时使用本地点名规则。

当前仓库默认关闭此功能（`GARDEN_ADDRESSEE_ONNX=0`）。模型权重单独提供，克隆仓库不会自动安装。启用方法、v11 文件校验值和目录见 [Worker 说明](workers/README.md)。请将三份运行文件放入独立目录 `minirbt_addressee_v11`，重启语音输入进程后生效。

### 模型来源与分发

底座和词表来自 HFL（哈尔滨工业大学与科大讯飞联合实验室）的 [MiniRBT-H256 固定版本](https://huggingface.co/hfl/minirbt-h256/tree/446e1b4012b10946f479563005700c54c9db3f7c)，采用 [Apache License 2.0](LICENSE-MiniRBT.txt)。该许可允许商用、修改和再分发，适用范围为上述模型及相关上游材料。花园内其他模型各自适用其许可。

本项目对底座进行了受话人二分类微调，将权重导出为 ONNX 并量化为 INT8（`model_int8.onnx`），将原词表整理为运行时分词配置（`tokenizer.json`），另附分类阈值和输入配置（`config.json`）。这些修改由本项目完成。

随扩展或单独分发模型时，须把许可证全文和来源、修改说明一并交给接收者，在修改过的文件中显著标明修改，保留适用的上游归属、版权及其他声明。如上游提供 NOTICE，须随包保留其中适用内容。发布前核对以上三份运行文件、版本和 SHA-256，确认许可证及声明实际进入分发包。

### 排查语音和截图

- 在 `routed` 事件中先看 `modelInvoked`、`modelTargets`、`modelAllExecute` 和 `modelReason`，再看最终的 `targets` 和 `routeReason`。上下文回退可能使两组目标不同。E2V 结果经语音识别和路由传到投递记录的 `emotion` 字段，情绪缺失时仍可处理语音。
- `other_view` 与 `capture_frame` 在发送截图命令前生成 `requestId`。排查缺图或旧帧时，用同一个 ID 对照请求、Unity 接收记录和返回帧。

## 目录清单

| 路径 | 用途 |
| --- | --- |
| `extension.json` | 扩展清单（`id: "vr-garden"`、`entry: "console-garden.exe"`、`defaultPort: 19390`、`healthPath: "/healthz"`） |
| `scene-map.json` | 从 Unity 场景提取的 1:1 真实花园几何（48 点可行走边界、16 个旋转建筑区、30 个座位等）；可在 `data/scene-map.json` 覆写 |
| `console-garden.exe` | 后端可执行文件（由 `console-garden/` 编译后拷至此目录） |
| `console-garden/` | 独立 Rust Cargo 包（不属于 `rust/Cargo.toml` workspace） |
| `workers/` | 模型子进程入口（`speech_output/` 与 `speech_input/` 已接通、`motion/` 使用 ARDY Mini；默认全关，热开关即时生效，详见 [`workers/README.md`](workers/README.md)） |
| `models/` | 模型权重目录（不进 Git、不随包分发，需自行放入 `speech_input/`、`speech_output/`、`motion/`；**不放也能跑**，三个模型子进程默认全关，关着的模块走降级或明确回「未接通」，不假装成功。具体权重路径见 [`workers/README.md`](workers/README.md)「自动发现」一节） |
| `data/` | 运行期数据（`garden.db`、`switches.json`、`voices.json`、`voices/{builtin,custom}/`），首次启动自动创建 |
| `workspace/` | 花园长会话共用工作目录，首次启动自动创建 |

> 2026-12-18（UC-L3）：原先与本文件重复的 `README.txt` 已删除（旧读者与 `.gitignore` 注释已同步指向 `README.md`）。

## 启动与端口

- 不要直接双击 `console-garden.exe`，请在 `UC.exe` 的 VR 花园页顶部总开关或左下服务浮卡中启动，由 `console-supervisor` 注入目录、监听地址与内部凭条环境变量拉起。
- 默认监听 `127.0.0.1:19390`；若 `19390` 被占用，控制面会先精准清理残留孤儿进程，仍被占则自动递推至 `19410..=19430`。
- 开启「局域网端口」（`lanEnabled=true`）并平滑重启后监听 `0.0.0.0:<port>`，局域网设备须先调用 `POST /v1/scene/connect` 握手换取独占 `vrToken`（`/v1/debug/*`、`/v1/sandbox/state` 与修改 `lanEnabled` 始终仅限本机回环）。Windows 局域网入站放行命令可在桌面端「常规与网络 → 防火墙命令」复制后自行执行。

## 八个持久化开关（`data/switches.json`）

经 `GET / POST /v1/config/switches` 读写（严格 camelCase）：

- `vrMode`（默认 `false`）：母开关；开则拉起 `speechInput` / `speechOutput` / `motion` 并锁定 `hearingRouting=true`，关则卸掉三个模型并解锁 `hearingRouting`。
- `speechInput` / `speechOutput` / `motion`（默认 `false`）：三路模型独立开关（VR 模式下仍可单独开关）。
- `hearingRouting`（默认 `false`）：听觉距离路由（关 = 2D 全场可闻；开 = 5m 原话 / 5–15m 旁听提醒 / 15m 外静默；VR 模式下锁定开启）。
- `randomWake`（默认 `false`）：空闲随机唤醒。
- `lanEnabled`（默认 `false`）：局域网监听开关（仅限回环修改，重启生效）。
- `concurrencyMode`（默认 `true`）：并发槽位开关（≥2 名在场 AI 时开=2 套、关=1 套串行；与 `vrMode` 完全独立）。

## 接入花园会话

在任意已接入 `console-mcp` 的宿主中新建会话，将工作目录指向 `<UC根目录>\extensions\vr-garden\workspace`，并绑定为 `purpose="garden"`（与办公室的 `purpose="office"` 互不干扰）：

```js
console_bind_session({ sessionId: "<当前会话ID>", purpose: "garden", workspace: "<花园工作区路径>" })
```

花园工作区内自动加载 `garden_read`、`garden_write` 与 `garden_pool_write`（并屏蔽普通 `pool_write`）；换会话时调 `console_switch_session({ purpose: "garden", workspace: "<花园工作区路径>" })`。

## 地标交互站位与画板贴图（2026-12-19）

`scene-map.json` 的 `spots` 有 7 个地标的 38 个站位（鲸鱼水池 8 个方向、中心凉亭 6、露天影院 6、画画区 5、温室小屋 5、花架牌桌 4、大猫雕像 4；南广场门是玩家入口，不设站位）。每个站位都在 Unity NavMesh 可走面内，四周留 0.4m 安全边距。`garden_write` 的步骤可用 `moveToSpot` 填地名或 `spotId`，地名会自动避开别人占着的站位。`lookAt` 也接受地名和 `spotId`。`garden_read(fields:[places])` 的每个地标带 `spots`，沙盘图标出蓝点。

写画板时服务端会把 SVG 渲染成 PNG 贴图（`update_board` 指令下发给 Unity）。画板读回字段里，`hasImage`/`hasPreviewImage` 是调用方给的预览位图，`hasTexture` 是服务端渲染的贴图；渲染失败不递增 `revision`，也不下发 `update_board`。

`garden_write` 顶层可选 `continueOnError`（默认 `false`）：某步失败时，默认中止后续步骤并标 `cancelled`；设 `true` 则失败只记在该步，后续步骤照常执行。

## 本地编译与测试

```powershell
$env:NO_PROXY = '127.0.0.1,localhost'
Set-Location extensions/vr-garden/console-garden
cargo test
cargo build --locked --release
Copy-Item target/release/console-garden.exe ../console-garden.exe -Force
```

## 联调优化运行开关（`data/link_opt.json`，2026-12-17）

经 `POST /v1/debug/link-opt` 运行期调整（不落盘），`GET /v1/debug/timeline` 查看耗时时间线。缺省新行为开启，某项写 `false` 回退旧行为；`steerBusy` 仅生产 `main.rs` 显式打开（测试默认关）。

| 开关 | 默认 | 一句话 |
| --- | --- | --- |
| `playerOnlyWake` | true | 只有玩家真实语音触发听觉唤醒 |
| `silentPresence` | true | 进退场只记历史不推送 |
| `silentMidNudge` | true | 5–15m 提醒只计数不推送 |
| `nearbyRealOnly` | true | 简报「5m 内正在说话」只列真实说话人+在播者 |
| `asyncTtsAck` | true | 语音写入回执异步返回，后台合成下发 |
| `wakeDedupe` | true | 按场景+原始录音 ID+目标原子去重 |
| `timelineTrace` | true | 记录全链路耗时时间线 |
| `steerBusy` | 生产 true | 忙会话必须同轮插话，禁止排队降级 |
| `addressedRouting` | true | 本地规则：只接受明确点名，不按群体称谓或注视选人 |

忙时门在 `src/wake_bridge.rs::garden_busy_gate`：唤醒前带内部凭条问宿主 `/console/status` 的 `gardenSteerSupported` / `activeTurn` / `gardenSameTurnHook`。支持插话且忙→同轮 steer；支持插话但空闲→正常唤醒；忙且不支持→`busy-no-steer` 不投；状态不明/缺字段→`busy-state-unknown` 不投；均不写队列、不事后补发。回执 `deliveryMode` 必须属于 `steer` / `same-turn-hook` / `nudge-new-turn` / `idle-queue-start`，忙时只认前两者，否则 `delivery-mode-busy-mismatch`。详见主仓 [VR 花园扩展说明](../../docs/VR花园扩展说明.md) 第 3.5 节。

## 动作时长与并发

在 `garden_write.steps[]` 的 `motion` 旁填写 `motionDurationSec`。默认 4 秒，可填 0.2 到 20 秒，按 20 fps 取最近的完整帧。缓存只复用时长匹配的动作。HTTP 对应字段为 `motion.durationSec`。

开启并发且至少两位 AI 在场时，ARDY 在下一次生成时切到双车道。关闭并发或在场 AI 减至一位后，下一次生成会等在途动作完成，再释放第二套生成核。两路共用一个进程和文本编码器。

## 左右手手势

`garden_write` 的每个步骤可以带 `gesture`。至少指定一只手。未指定的手沿用原动画。以下例子先做双手手势，再配合举手动作做右手手势。

```json
{
  "steps": [
    {"gesture": {"left": "peace", "right": "thumbs_up", "durationMs": 1500}},
    {"motion": "A person raises their right hand to shoulder height, points forward and lowers the hand.", "motionDurationSec": 5.5, "gesture": {"right": "point"}}
  ]
}
```

| 值 | 手型 |
|---|---|
| `relax` | 自然放松 |
| `open` | 张开五指 |
| `fist` | 握拳 |
| `point` | 伸食指 |
| `peace` | 比耶 |
| `thumbs_up` | 竖拇指 |

单独使用时下发 `play_gesture`，时长默认 1500 毫秒，允许 250 到 10000 毫秒。独立手势无需加载动作模型。若身体动作因未配置模型或开关关闭被跳过，仍下发手势。

同一步的身体动作生成或复用成功时，手势随 `play_motion` 一起下发，时长跟随动作轨道，忽略 `durationMs`。缓存只保存身体轨道，复用时可以更换手势。手型由 Unity 依据 Avatar 绑定姿态计算，手臂朝向和手腕旋转由身体动作控制。角色需要完整的目标手指骨骼。

当前 `retarget.json` 的骨架和映射版本均为 2。大肥鱼 52 根，Codex 和猫猫各 51 根，均包含 30 根手指骨骼和两根脚趾骨骼。双眼由注视系统控制。
