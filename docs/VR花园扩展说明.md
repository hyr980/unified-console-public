# VR 花园扩展说明（`extensions/vr-garden`）

本文档严格按现行源码整理，涵盖可选扩展（DLC）托管机制、`console-garden` 后端协议、`console-mcp` 花园工具条件加载以及 UC 桌面端 2D 沙盘界面。

---

## 1. DLC 架构与零残留边界

- **物理位置**：`<UC 根目录>/extensions/vr-garden/`，入口清单为 `extension.json`（只读契约）。
- **编译解耦**：`extensions/vr-garden/console-garden/` 是独立 Cargo 包，**不在**主仓 `rust/Cargo.toml` 的 workspace members 中；删掉整个 `extensions/vr-garden/` 目录后，主仓编译、测试、桌面端导航、服务状态灯与 MCP 工具表均零残留。
- **不自启动**：控制面 `console-supervisor` 扫描到 `extension.json` 后只登记为「已安装、未启动」（当前显式忽略清单中的 `autostart` 字段），不占进程、不占端口；仅在用户手动点开启或调用启停接口时拉起。
- **零硬编码宿主/角色名**：扩展前后端不硬编码特定成员名或宿主列表，成员来自 UC 控制面与办公室登记表，花园会话绑定动态读取 `control/bindings.json` 中 `purpose="garden"` 的记录。

### 目录结构

```text
extensions/vr-garden/
├── extension.json         # 扩展清单（id/entry/defaultPort=19390/healthPath=/healthz/*Rel）
├── scene-map.json         # 真实 Unity 花园 1:1 几何地图（可选由 data/scene-map.json 覆盖）
├── console-garden.exe     # 编译后的后端二进制（分发态优先路径）
├── console-garden/        # 独立 Rust 后端源码
├── workers/               # 三个重型模型子进程入口目录（speech_input / speech_output / motion，默认全关）
├── models/                # 模型权重目录（不进 Git、不随包分发，需自行放置）
│   ├── speech_input/      # 语音转写权重
│   ├── speech_output/     # 语音合成（TTS）权重
│   └── motion/            # 动作生成权重
├── data/                  # 运行期数据（首次启动自动创建）
│   ├── garden.db          # SQLite：快照、去重、回执、指令、座位、历史、画板、牌桌、动作索引
│   ├── switches.json      # 8 个持久化运行开关
│   ├── voices.json        # 各角色音色配置
│   └── voices/
│       ├── builtin/       # 内置音色（wav/mp3/ogg/flac）
│       └── custom/        # 用户自定义音色（wav/mp3/ogg/flac）
└── workspace/             # 花园长会话共用工作目录（首次启动自动创建）
```

---

## 2. 控制面托管（`console-supervisor`）

实现在 `rust/crates/console-supervisor/src/extensions.rs` 与 `server.rs`：

- **扩展根发现顺序**：`UC_EXTENSIONS_DIR` → 安装根判据 `<UC 根目录>/extensions` → 兜底 `<exe 同级>/extensions` 与 `<仓库根>/extensions`。
- **HTTP 管理路由**：
  - `GET /extensions`：强制重扫并返回所有扩展详情（`port`、`defaultPort`、`portFallback`、`pid`、`workspacePath`、`dataPath`、`modelsPath`、`workersPath`、`lanAddress`、`lanEnabled`、`firewall`）。
  - `POST /extensions/:id/start`：建 `workspace/` 与 `data/`，读 `data/switches.json` 的 `lanEnabled`，按顺序查找入口 exe（`<ext>/<entry>` → `<ext>/<stem>/target/release/` → `debug/`），注入固定环境变量并等待 `/healthz` 就绪（上限 15 秒）。
  - `POST /extensions/:id/stop`：Windows 下用 `taskkill /F /T /PID` 终止整棵进程树并等待端口释放（上限 6 秒）。
  - `POST /extensions/:id/restart`：幂等平滑重启（若在跑则先停并等端口释放，再重新拉起；未在跑等价于 `start`）。
  - `GET /status`：在 `extensions.items` 中返回 1 秒 TTL 缓存的扩展摘要；`stop_all` 同步调用 `stop_all_extensions`。
- **端口递推与孤儿清理**：
  - 默认端口 `19390` 若被占用，先通过 `netstat -ano -p TCP` + PowerShell 获取监听者 PID 与 exe 绝对路径；仅当 PID 不在托管列表且规范化 exe 路径严格匹配本扩展入口时清理孤儿进程。
  - 若仍被其他程序占用，自动递推至 `19410..=19430`（刻意跳过 `19391..=19409` UC 保留端口段）。
- **注入环境变量**：`GARDEN_PORT`、`GARDEN_DATA_DIR`、`GARDEN_WORKSPACE_DIR`、`GARDEN_MODELS_DIR`、`GARDEN_WORKERS_DIR`、`GARDEN_LISTEN_HOST`（`lanEnabled=true` 注入 `0.0.0.0`，`false` 显式注入 `127.0.0.1`）、`CONSOLE_DATA_ROOT`、`CONSOLE_INTERNAL_TOKEN`。
- **Windows 防火墙只读检测**：`GET /extensions` 运行带 2 秒超时的 `netsh advfirewall firewall show rule name=all dir=in verbose`（1 秒缓存，兼容中英文标签），严格核对「已启用 + 入站 + 含专用网络 Private + 允许 + 程序路径匹配」。仅生成放行命令文本供用户手动执行，绝不自动提权修改系统防火墙。

---

## 3. 后端能力与 HTTP 接口（`console-garden`）

实现在 `extensions/vr-garden/console-garden/src/`，Axum 0.8 + SQLite，监听由 `GARDEN_LISTEN_HOST` 与 `GARDEN_PORT` 决定。

### 3.1 八个运行开关（`data/switches.json`）

`GET /v1/config/switches` 读取、`POST /v1/config/switches` 局部更新（严格 `camelCase` + `deny_unknown_fields`，空补丁回 400）：

| 键名 | 默认值 | 说明与联动规则 |
| --- | --- | --- |
| `vrMode` | `false` | 母开关：`false → true` 拉满 3 个重型模型并置 `hearingRouting=true`；`true → false` 关掉 3 个重型模型、`hearingRouting` 解锁并保留当前值 |
| `speechInput` | `false` | 语音转写子进程开关（VR 模式下仍可单独开关） |
| `speechOutput` | `false` | 语音合成（TTS）子进程开关（VR 模式下仍可单独开关） |
| `motion` | `false` | 动作生成子进程开关（VR 模式下仍可单独开关） |
| `hearingRouting` | `false` | 听觉距离路由：关 = 全场在场角色听原话；开 = 按 5m/15m 衰减；**`vrMode=true` 期间强制锁定 `true`**（尝试设 `false` 回 400） |
| `randomWake` | `false` | 空闲随机唤醒开关 |
| `lanEnabled` | `false` | 局域网开放偏好（需经控制面重启注入 `0.0.0.0` 生效）；**仅限回环修改**，局域网提交直接 403 |
| `concurrencyMode` | `true` | 并发槽位开关（≥2 名在场 AI 时开=2 套、关=1 套串行；≤1 名恒 1 套）；**与 `vrMode` 完全独立，互不影响** |

### 3.2 局域网三层鉴权（`auth.rs`）

通过 `ConnectInfo<SocketAddr>` 区分 `Loopback`（`127.0.0.0/8` / `::1`）与 `Lan`（含本机网卡局域网 IP）：

| 来源 | 放行范围 | 说明 |
| --- | --- | --- |
| 本机回环 | 全部路由 | 含 `/v1/debug/*`、`/v1/sandbox/state` 与修改 `lanEnabled` |
| 局域网未握手 | `GET /healthz`、`POST /v1/scene/connect` | 其他路由无令牌回 401、错令牌或未握手 IP 回 403 |
| 局域网已握手 | `/v1/scene/*`、`/v1/read`、`/v1/write`、`/v1/assets/*`、`/v1/status`、`GET/POST /v1/config/voices`、`GET/POST /v1/config/switches`（禁改 `lanEnabled`） | 仅允许**单台设备独占绑定**（IP + `vrToken` + `sceneRunId`，支持 `X-VR-Token` 或 `Authorization: Bearer`），同 IP 重连换发新令牌并作废旧令牌，第二台设备握手回 403；令牌仅存内存，重启失效 |
| 严禁局域网 | `/v1/debug/*`、`/v1/sandbox/state`、`POST /v1/config/switches` 中含 `lanEnabled` | 一律 403 |

### 3.3 空间位置单一权威、三态呼叫、听觉路由与 2D 沙盘闭环

- **单一位置权威（`SpatialAuthority::Sandbox | Vr`）**：
  - 未连接 VR 时为 `sandbox`，2D 沙盘可写坐标、移动、落座/起身。
  - 局域网 VR 调用 `POST /v1/scene/connect`（未指定 `sceneRunId` 且已有含在场角色的沙盘实例）时**无缝接管**该实例，保留所有在场角色原位并切换权威为 `vr`；此时 `/v1/debug/presence` 改坐标返回 409，`/v1/debug/player-speech` 文字发话仍可用。
  - 调用 `POST /v1/scene/disconnect` 释放独占绑定并将权威切回 `sandbox`。
- **三态呼叫进房（`POST /v1/scene/call`）**：
  - 状态分 `absent` / `calling` / `present`；无 `purpose="garden"` 绑定时直接拒绝且不进 `calling`；已在场或已在呼叫时幂等返回。
  - 送达唤醒后进入 `calling`，30 秒内未进场通过惰性求值自动退回 `absent`；AI 调 `garden_write(enter=true)` 或 `leave=true` 时立即清掉 `calling`。
  - 在 `sandbox` 权威下，AI `enter=true` 会自动在安全点落入 `snapshot.characters` 并持久化，保证画布可见、听觉路由可触达、后续 `moveTo`/`sit` 生效；`leave=true` 与 `debug_presence(present=false)` 同步释放数据库占座。
- **听觉路由与 3/8/10 句刹车（`utterance.rs` / `brake.rs`）**：
  - 玩家说话清空刹车计数；AI 说话时若玩家在 5m 内则第 3 句停 AI→AI 二次路由，若玩家不在 5m 内则第 8 句附收尾提示、第 10 句熔断。
  - `hearingRouting=false` 时全场在场 AI 均收原话；`hearingRouting=true` 时 5m 内收原话、5–15m 在 20 秒内累计 5 次玩家发言触发旁听提醒、15m 外静默。
  - 在 `sandbox` 权威下，AI 通过 `POST /v1/write` 提交 `speech` 会同步走 `deliver_utterance` 写入上帝视角（`kind: "routed"`）并路由给同场其他在场 AI。
- **真实 Unity 场景地图（`scene-map.json` / `map_render.rs`）**：
  - 优先读 `<data_dir>/scene-map.json`，缺失时若上级目录存在 `extension.json` 则读 `<ext_dir>/scene-map.json`，仍缺失或损坏则回落内置默认花园。
  - 当前 `extensions/vr-garden/scene-map.json` 从 Unity 场景 `VRGarden_Island.glb`、`Stage2WalkableBoundary.cs`、`GardenBuiltinSeats.cs` 1:1 提取（范围 `X[-34, 34] × Z[-24, 24]`，含 17 点八角岛屿轮廓、48 点可行走边界、16 个旋转建筑多边形、11 张长椅、59 块石板路、31 棵树、42 丛灌木、34 块山石、33 盏路灯与 30 个座位，其中西南凉棚三椅映射为 `card-seat-1/2/3`）。
  - 2026-12-19：`navMesh` 字段保存 Unity `NavMesh.CalculateTriangulation()` 导出的真实可走面三角网（`vertices` 为 `[x,z]`、`triangles` 为下标三元组），是可行走正本；沙盘图绿色可走面、`/v1/sandbox/state` 的 `map.navMesh` 与 UC 前端 `isWalkablePoint` 统一使用它，旧的 `walkablePolygon` 只作回退。
  - `spots` 字段保存 7 个地标的 38 个交互站位（鲸鱼水池 8、中心凉亭 6、露天影院 6、画画区 5、温室小屋 5、花架牌桌 4、大猫雕像 4；南广场门是玩家入口，不设站位）。每个站位含 `spotId`/`place`/`position`/`lookAt`/`yaw`，生成脚本校验全部在 NavMesh 可走面内且彼此间距 ≥1.2m。
- **共享画板（`read(board)` / `write(board)`）**：整块覆盖矢量 SVG、摘要与可选预览位图（`{ data, mimeType }` 成对校验），与 `requestId` 去重同事务落库。
  - 2026-12-19：写画板（仅 SVG 也可）时服务端用 `resvg` 将 SVG 栅格化为 PNG 贴图（image 资源 `board-tex-<sceneRunId>-<revision>`），通过 `update_board { assetId, revision }` 指令下发给 Unity 贴到画板材质；`/v1/scene/connect` 回包带 `board { assetId, revision }` 供进园恢复。渲染在 `spawn_blocking` 锁外完成；渲染失败不递增 `revision`、沿用旧贴图、不下发 `update_board`。
  - 画板读回分三种字段：`hasImage`（= `hasPreviewImage`，调用方给的预览位图）、`hasTexture`（服务端是否已渲染贴图）。`/v1/sandbox/state` 同步带这三个字段。
- **斗地主裁判（`cards.rs`）**：标准三人斗地主牌型判定与叫/抢地主流程，手牌按 `character_id` 严格隔离，底牌未翻前不暴露；`card-seat-1/2/3` 坐满自动开局落盘，并在首家为 AI 时自动发送牌桌唤醒（不计闲聊刹车）；`GET /v1/sandbox/state` 仅返回 `"player"` 视角。
- **音色双目录（`voices.rs`）**：扫描 `data/voices/builtin/` 与 `data/voices/custom/`（仅认 `wav`/`mp3`/`ogg`/`flac`），配置落 `data/voices.json`；语速夹至 `0.5..=2.0`、音量夹至 `0.0..=1.0`；文件缺失按「自定义 → 同名内置 → 首个内置 → 模型缺省」回退并在 `resolved` 明示 `fellBack` 与 `fallbackReason`。

### 3.4 主要 HTTP 路由一览

| 方法与路径 | 权限 | 用途 |
| --- | --- | --- |
| `GET /healthz` | Public | 无锁就绪探针 |
| `POST /v1/scene/connect` | Handshake | 连接/重连/局域网独占握手与 VR 无缝接管 |
| `POST /v1/scene/disconnect` | LoopbackOrVr | 释放 VR 独占绑定并切回 `sandbox` 权威 |
| `POST /v1/scene/call` | LoopbackOrVr | 三态呼叫指定角色进房 |
| `POST /v1/scene/events` | LoopbackOrVr | Unity 上报现场快照/录音/触碰/进出场/播放进度 |
| `GET /v1/scene/commands` | LoopbackOrVr | Unity 长轮询领取待执行指令 |
| `POST /v1/read` | LoopbackOrVr | 工具读：`nearby` / `places` / `interactables` / `history` / `motion_index` / `other_view` / `board` / `map` / `cards` |
| `POST /v1/write` | LoopbackOrVr | 工具写（按 `(scene, characterId, requestId)` 幂等去重，指纹覆盖全部字段含 `board` / `cardAction` / `stopSpeech`） |
| `PUT/GET /v1/assets/{asset_id}` | LoopbackOrVr | 音频与多媒体资源存取 |
| `GET/POST /v1/config/switches` | LoopbackOrVr（`lanEnabled` 仅回环） | 查询与修改 8 个运行开关 |
| `GET/POST /v1/config/voices` | LoopbackOrVr | 列出双目录音色（`voiceId`）与读写每角色配置 |
| `GET /v1/status` | LoopbackOrVr | 开关、在场 AI 数、生效槽位、模型状态、实例摘要、局域网状态 |
| `GET /v1/sandbox/state` | LoopbackOnly | 桌面端 2D 沙盘结构化快照（地图、角色、三态、占座、画板、玩家视角牌桌、动态 `garden` 绑定） |
| `POST /v1/debug/presence` | LoopbackOnly | 本机沙盘放置/拖拽/请出角色 |
| `POST /v1/debug/player-speech` | LoopbackOnly | 本机文字发言，走完整听觉路由与唤醒链 |
| `GET /v1/debug/events` | LoopbackOnly | 上帝视角事件流（`{ seq, time, kind, summary, data }`） |
| `GET /v1/debug/timeline?afterMs=&limit=` | LoopbackOnly | 全链路耗时时间线（内存环形缓冲 4000 条，不存音频；`timelineTrace` 开时记录 route/wake/tts 等阶段） |
| `POST /v1/debug/link-opt` | LoopbackOnly | 运行期调整联调优化开关（接受 snake_case / camelCase，不落盘；持久化写 `data/link_opt.json`） |

### 3.5 联调优化运行开关（`LinkOpt`，2026-12-17 实施版）

`console-garden/src/ops.rs`：`LinkOpt` 读写 `<data_dir>/link_opt.json`（缺省=新行为开启；某项写 `false` 回退旧行为），挂在 `AppState.ops`；`main.rs` 对生产显式打开 `steerBusy=true`（测试/旧调用方默认 `false` 保持旧行为）。`POST /v1/debug/link-opt` 可运行期逐项切换并立即返回完整快照。

| 字段 | 默认 | 作用 |
| --- | --- | --- |
| `playerOnlyWake` | `true` | 只有玩家真实语音触发听觉唤醒；AI 普通发言只写旁听历史 + 刹车计数 |
| `silentPresence` | `true` | 进退场事件只记历史，不推送会话 |
| `silentMidNudge` | `true` | 5–15m 旁听提醒只计数，不推送会话 |
| `nearbyRealOnly` | `true` | 简报「5m 内正在说话」只列说话人 + 真实在播音者，按听者位置算 XZ 距离（`brief.rs::nearby_speakers_for_listener`） |
| `asyncTtsAck` | `true` | 文本写入回执异步返回，合成/落盘/下发在后台进行，失败可查 `/v1/status` |
| `wakeDedupe` | `true` | 投递前按「场景#原始发言 ID（audioAssetId/eventId）#目标」原子占位去重；失败释放允许重试；同文不同录音不丢 |
| `timelineTrace` | `true` | 记录 `/v1/debug/timeline` 耗时条目 |
| `steerBusy` | 生产 `true` | 花园唤醒必须同轮插话，禁止排队降级（`wake_bridge::deliver_garden_brief.require_steer_when_busy`） |
| `addressedRouting` | `true` | 玩家明确点名时，仅选择听距内的目标。未点名、纯群体指令和要求群体任选一人的指令都不选人。 |

补充实现位置：

- **唤醒分流**。玩家明确点名可选一人或多人，空结果不按注视、近期对话或空闲顺序补人。其余可听者只记旁听历史。AI 定向消息仍按目标 ID 传递。可选 MiniRBT v11 检查玩家话语前 16 字，模型和配置见 [Worker 说明](../extensions/vr-garden/workers/README.md)。
- **分句首播与整组停播**（`src/speech.rs`、`http/tools.rs`、`http/steps.rs`、`http/scene.rs`）：`SpeechQueue::split_sentences` 按自然句末（`。！？；!?;` 换行）拆句，多句回复写成多条 Reply（`<base>::s0、::s1…`，单句保持原名）；`take_for_synthesis` 同组严格按序（前序未 Ready 不取下一句），不同组并发；`synthesize_one_job`/`pump_speech` 的后续 jobs 真正派发而不是丢弃；`steps.rs` 的组令牌 `<base>::speech{i}` 等整组分句全部到终态才放行下一步；`stop_speech` 用 `split_sentence_suffix` 拆后缀并整组取消。
- **时序与语音细节**：`moss_tts_engine.encode_reference` 按路径 + mtime + size 缓存参考音色编码；worker 回报 `voice` 摘要（是否回退内置声线、参考文件、实际 voiceId，回退时显式告警 `voice_fallback`）；`timeline` 只存时间与元数据。
- **忙时门 `wake_bridge.rs::garden_busy_gate`**：花园唤醒前带内部凭条 `GET <host>/console/status` 读 `gardenSteerSupported`、`activeTurn`、`gardenSameTurnHook`。分派：`(支持插话, 空闲)→Free`（修复旧版把支持插话的空闲宿主误当忙）；`(支持插话, 忙)→SteerCapable`；`(支持插话, 状态未知)→Unknown`；`(不支持, 空闲)→Free`；`(不支持, 忙)` 仅 `gardenSameTurnHook=true` 时 `SameTurnHook`，否则 `BusyNoSteer`；缺字段/不可达 `Unknown`。后两者直接回 `Silent{busy-no-steer|busy-state-unknown}`，**不写队列、不回落直写**。
- **回执校验**：`WakeReport::Woke` 增 `delivery_confirmed`（`to_json` 的 `confirmed`；仅 `steer`/`same-turn-hook`/`nudge-new-turn` 为真，`idle-queue-start` 仅表示已写进空闲队列不算已启动）；打开 `require_steer_when_busy` 时只接受回执 `deliveryMode ∈ {steer, same-turn-hook, nudge-new-turn, idle-queue-start}`，否则 `delivery-mode-not-same-turn`；若本端判定忙却收到空闲路径回执（`nudge-new-turn`/`idle-queue-start`）按 `delivery-mode-busy-mismatch` 未投递处理，不补发。
- **调试入口扩展**：`POST /v1/debug/player-speech` 新增可选 `directTo`（AI 定向 @）、`originEventId`（复用同一原始录音 ID 验去重）、`gaze`、`recent`，回执带 `targets`/`historyOnly`/`deduped`/`routeReason`/`allExecute`。

---

## 4. MCP 工具接入（`console-mcp`）

实现在 `rust/crates/console-mcp/src/garden.rs`、`tools.rs`、`server.rs`（2026-12-16 起为三端统一懒加载的真懒加载形态）：

- **条件加载**：以 1 秒 TTL 探测 `extensions/vr-garden/extension.json`；未安装时完全隐藏，直接调用返回 `-32602`。
- **`tools/list` 只列极简常驻表（完整 schema，不再 slim 折叠）**：
  - 普通工作区 10 个：`console_status`、`console_whoami`、`console_register_session`、`console_bind_session`、`memory_search`、`memory_get`、`memory_write`、`memory_call`、`office_call`、`console_tools`。
  - 正式花园工作区（`extensions/vr-garden/workspace`）9 个：`garden_presence`、`garden_read`、`garden_write`、`garden_pool_write`、`console_whoami`、`console_bind_session`、`memory_search`、`memory_get`、`console_tools`。
  - 测试工作区借绑放行：`purpose="garden"` 绑定指向当前工作区时，常驻 10 个普通工具 + `garden_presence`/`garden_read`/`garden_write`（**不**加载 `garden_pool_write`，也**不**屏蔽普通 `pool_write`）。
- **统一懒加载入口 `console_tools({action:"list"|"schema"|"call", name?, args?})`**：列出全部可调用工具（含隐藏低频工具 `bili_*`/`douyin_*`/`git_*`/`office_tools`/`now`/`tool_schema`/`console_catalog` 与非花园工作区的 `garden_*`）、查完整 schema、按 `name+args` 调用（等价于 `tools/call`，保留图片块）。旧工具名直调与 `tool_schema` 别名保持兼容。
- **花园工具协议（v2）**：
  - `garden_presence({action:"enter"|"leave", requestId?})`：进/退场独立工具（从 `garden_write` 剥离）；花园侧仍是 `WriteRequest.interaction = {op:"enter"|"leave"}`。
  - `garden_read({fields?: string[], historyLimit?, radiusM?, limit?, sinceSeq?, query?})`：**合并单查询**（花园 `ReadQuery::Query { kind:"query", … }`）。
    - 不传 `fields`：一次返回默认全套**文本**现场——`nearby`（自己与在场的人：位置/朝向/姿态/距离）、`places`（`scene-map.json` 的 8 地标 + 16 功能区，每个地标带 `spots` 站位列表）、`seats`（30 个座位及占座状态）、`interactables`（座位 + 画板 + 38 个 `spot` 点，带 `occupiedBy`）、`history`（本角色可感知，默认 10 条）、`motion_index`、`board`（含 `hasPreviewImage`/`hasTexture`）、`cards`。
    - 传 `fields`：按需一次取回指定项（可多项）。`view`/`map`/`board` 的图放进 `payload.images.{view,map,board}`，MCP 自动抽成多块标准 `image` content；`payload.pending` 带地图摘要/取景指令 ID 等异步说明。`map` 图例含 `SPOT` 蓝点，显示 38 个交互站位。
  - `garden_write({requestId?, continueOnError?, steps:[Step…]})`：**有序步骤数组**（`WriteRequest.steps: Vec<WriteStep>`，旧扁平单步写法仍由后端兼容，但 MCP 只发 `steps` 形态）。
    - 跨步按数组顺序在 VR 中依次执行，同一步内多字段并发执行。Step 字段：`text`/`to`/`voiceId`、`motion`、`gesture`、`expression`、`moveTo`、`moveToSpot`、`follow`、`lookAt`、`sit`/`stand`/`touch`、`stopSpeech`、`board`、`cardAction`。
    - `moveToSpot`：走到地标交互站位，填 `spotId`（如 `pool-03`）或地名（如 `鲸鱼水池`）；地名自动挑一个未被别人占用的同地标站位（0.75m 内有人算占用，自己站着的点在同地名再走一次时会让开），解析结果就是普通 `move_to` 坐标。
    - `lookAt` 支持角色 id、`player`、物体名，以及地标名/站位 id（Unity 侧解析为注视点 `lookAt` 坐标）。
    - `text` 是直接喂本地 **MOSS-TTS** 的自然口语（不要 Markdown/舞台括号）；`motion` 是直接喂本地 **Kimodo-SOMA** 的具体可见肢体动作描述。
    - MCP 为每步填 `requestId`（第一步=顶层 `requestId`，其余带 `::stepN` 后缀）与 `replyId`（`<agentId>::<requestId>`）。
    - 回执 `WriteResponse.steps[]`：`{stepIndex, requestId, status: accepted|skipped|queued|failed|cancelled, skipped:[{item,reason}], accepted:[…], routedTo:[…], reason?}`。
    - 中断语义：同角色新 `garden_write` 覆盖取消该角色尚未开始的旧排队步骤；正在播的语音除非显式 `stopSpeech` 否则自然播完；中途某步失败默认中止后续步骤并回报原因（后续步骤 `status="cancelled"` + `reason`）；传 `continueOnError: true` 时失败只记在该步，后续步骤照常执行（异步指令失败也会回写该步 `outcomes` 为 failed）。
  - `garden_pool_write`：仅在已装扩展且当前工作区匹配花园专用工作区时加载（同时屏蔽普通 `pool_write`），写入竞争档时自动注入 `sourceSpace: "vr-garden"`。
- **花园会话换会话**：调用 `console_switch_session({ purpose: "garden", workspace: "<花园工作区>" })` 只替换 `garden` 绑定，不影响 `office` 绑定。

### 4.1 写操作双路分发与按需降级（`console-garden`）

- **路 A（直转其他在场 Agent 会话）**：步骤带 `speech` 或 `touch` 时触发；不进 TTS/Kimodo、不等 Unity 回传；严格沿用现行听觉距离路由（5m 原话 / 5–15m 旁听提醒 / 15m 外静默）与 3/8/10 句刹车，只在触发原话/触碰时唤醒对方；`brief.rs` 的简报里打包带上同次附带的动作描述与表情；纯无声动作/表情/走动只记现场状态与上帝视角（`act` 事件），不单独唤醒。
- **路 B（进本地模型 → 下发 Unity）**：按 `steps` 顺序生成并下发；`speechOutput`/`motion` 子开关关闭或未配置时对应项优雅跳过（不报错、不堵 `SpeechQueue`、不拖累同一步其他确定性控制指令），回执里如实标注 `skipped[].reason`；`expression` 经 `CommandBody::SetExpression` 下发。
- **保序放行**：`step_ctx: HashMap<(sceneRunId, characterId), CharStepCtx>` 记录每步发出的指令/发言/动作令牌；Unity `CommandResult`（经 `/v1/scene/events`）或 `speech_progress completed` 到终态后锁外放行下一批；状态可在 `GET /v1/status` 的 `stepSequences` 查看。
- **局域网监听门控**：未开 VR 模式（`vrMode!=true`）时 `console-garden` 强制只绑本机 `127.0.0.1`；`console-supervisor` 的 `read_lan_enabled` 同步改为 `lanEnabled && vrMode` 才注入 `0.0.0.0`。
- **成员卡 ↔ Unity 模型名**：`data/members.json`（`{ "members": { agentId: unityModel } }`，如 `fish→deepseek`、`codex→chatgpt`、`antigravity→gemini`，零硬编码）；`GET/POST /v1/config/members`（整体 `members` 替换或 `patch` 局部，空串=删除）；`/v1/scene/connect` 回包、`/v1/status`、`/v1/scene/commands` 回包均带 `modelNames`。

---

### 4.2 动作轨道与手势

- `console-garden` 将 Kimodo 的 SOMA77 BVH 按 `retarget.json` 转换为 Unity Humanoid 旋转轨道。扩展根目录与后端目录的规格应一致。更换映射后需更新目标骨架版本，防止沿用旧缓存。
- `gesture` 可单独发送，也可与 `motion` 配合。独立手势使用 `play_gesture`，组合手势附在 `play_motion` 上。手型由 Unity 根据角色的 Avatar 绑定姿态计算。参见[手势枚举、时长与示例](../extensions/vr-garden/README.md#左右手手势)。
- 更新时同步使用支持手势的 MCP、花园后端和 Unity 客户端。检查 MCP 的 `garden_write` 是否列出 `gesture`，再分别测试独立手势和带身体动作的手势。
- 桌面端通过 `/v1/status` 显示在场人数、可用并发槽和启用原因。语音合成和动作生成按需启用第二个生成核心。语音合成目前是**两个独立 worker 进程各装一份** codec（实测多一份约 +123 MB 工作集，见 CHANGELOG「2026-12-17 每日审查 #1526 修复」M1，已评估不改写）；动作生成的文本编码器由 lane=0 单独拉起共享 llama-server、lane=1 只连；语音识别始终单实例。
- **重定向（retarget）不占异步线程**：新生成动作在 `dispatch_motion` / `dispatch_step_motion` 里的 `retarget_for_character` 走 `tokio::task::spawn_blocking`（2026-12-18 审查 M2）；失败（无角色规格 / 源包缺关节 / 规格非法 / 任务异常）一律把作业标 `Failed` 并写清原因，**不把源 BVH 当轨道下发**，steps 路径同时中止该角色剩余步骤。

## 5. UC 桌面端 2D 沙盘界面（`desktop/`）

- **动态集成**：`App.tsx` 与 `client.ts` 根据控制面 `/status` 的 `extensions.items` 动态显示左侧导航「VR 花园」、左下状态胶囊额外绿点与浮卡启停/重启按钮、日志页「VR 花园」过滤项；Tauri 壳层通过 `extension_request` 动态解析并缓存扩展端口（4 秒 TTL）。
- **页面结构**（`VrGardenPage.tsx` + `components/garden/*`）：
  - **顶栏胶囊**：服务总开关（启动/停止）、端口下拉（平滑重启/停止/打开工作区弹窗）、画板、牌桌与 LAN 指示灯。
  - **2D 沙盘画布（`GardenCanvas2D.tsx`）**：基于 `scene-map.json` 旋转多边形绘制真实花园布局；支持点击可行走区移动、`WASD` 移动、`E` 入座/起身、拖拽 AI、中键/右键平移、滚轮缩放、听觉环（5m/15m）与发言气泡；停服后平滑淡出并卸载，不可交互。
  - **左侧聊天/事件双模式栏（`GardenFeedRail.tsx`）**：单 DOM 弹簧折叠（`268px ↔ 64px`），收起时事件以实心圆角绿块堆叠，展开支持「聊天 / 事件」切换与玩家发言输入。
  - **右侧双独立折叠列（`GardenRightColumn.tsx`）**：右上切换「成员」（复用 `SidebarMemberList` + 手风琴详情 + 内嵌音色子菜单）与「常规与网络」（并发模式、随机唤醒、局域网端口与平滑重启、地址复制、防火墙检测）；右下独立「VR 模式」卡（母开关 + 3 模型开关 + VR 下锁定的听觉路由）。
  - **底部斗地主牌桌与弹窗（`GardenCardTable.tsx` / `GardenModals.tsx`）**：入座自动弹出扑克牌桌；弹窗覆盖花园工作区与 `purpose="garden"` 绑定态、共享画板（SVG + 位图预览）、Windows 防火墙 `netsh` 放行命令。

---

## 6. 编译与测试

```powershell
# 1. 运行 console-garden 全量单元测试与集成测试
$env:NO_PROXY = '127.0.0.1,localhost'
Set-Location extensions/vr-garden/console-garden
cargo test

# 2. 编译发布版并拷到扩展根目录
cargo build --locked --release
Copy-Item target/release/console-garden.exe ../console-garden.exe -Force

# 3. 编译主仓控制面与 MCP（如改动了主仓）
Set-Location ../../../
cargo build --locked --release --workspace --manifest-path rust/Cargo.toml

# 4. 编译桌面端开发版 UC.exe（自动同步到仓库根目录 UC.exe）
npm run build:tauri
```
