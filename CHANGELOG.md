# 更新日志

记录 UC（Unified Console）面向使用者的主要变化。功能状态以对应版本源码和验收记录为准，不把源码入仓等同于安装包已发布。

## 未发布

<a id="0.1.6"></a>

## 0.1.6 · 2026-12-19

详见 [0.1.6 更新说明](docs/release-notes-0.1.6.md)。

- VR 花园画板：写画板时服务端把 SVG 栅格化为 PNG 贴图，经 `update_board` 下发给 Unity 贴到 `NW_SVG_Board_Canvas`，`connect` 回包带 `board` 供进园恢复；读画板区分 `hasPreviewImage`（预览位图）与 `hasTexture`（服务端贴图）。渲染在锁外完成，失败不递增 `revision`、不下发 `update_board`。
- VR 花园地标交互站位：`scene-map.json` 新增 `spots`（7 个地标共 38 个站位，全在 Unity NavMesh 可走面内）；`garden_write` 步骤新增 `moveToSpot`（地名自动避让已占站位）；`lookAt` 支持地名/站位 id；`garden_read` 的 `places` 与 `interactables` 带站位；沙盘图与 UC 画布标出站位。
- VR 花园 `garden_write` 顶层新增 `continueOnError`（默认 `false` 保持原中止语义）；修复 `steps` 异步失败回写、同批多角色放行覆盖等问题。
- VR 花园沙盘图与 UC 前端统一以 Unity `navMesh` 三角网为可行走正本；修复重启花园后 Unity 桥不自动重连（长轮询 404 自动重连，带次数上限）。
- 修复 Unity 装配器在角色被隐藏后找不到驱动导致所有指令回「未注册执行器」的问题。

<a id="0.1.5"></a>

## 0.1.5 · 2026-12-19

- Windows 默认安装包包含控制面、MCP、办公室、记忆库、Git 和 B 站六个后端。抖音保留源码，默认包不含抖音后端。详见 [0.1.5 更新说明](docs/release-notes-0.1.5.md)。
- 办公室管理操作增加权限校验，附件交付失败时保留任务供重试。修复并发登记与绑定覆盖、过期日志游标和已归档会话误唤醒问题。
- 交接按本人和工作区完整路径查询。加强记忆读写隔离，删除遇到事务提交失败时尝试回滚并恢复附件，分别报告恢复结果。情绪引擎保留 v3 和关闭模式。
- Git 页面修复重复添加、仓库查询结果乱序及发布附件误恢复。桌面端收紧文件读取和命令调用范围。
- 可选花园扩展使用 MiniRBT v11，仅接受明确的单人或多人点名。纯群体指令与空目标不唤醒，逻辑通道分别累计超时。

- 修复 Codex 桌面代理仍在运行却因登记丢失导致办公室、花园唤醒返回 `no-proxy` 的问题。代理每 2 秒检查一次，恢复缺失登记时保留其他实例已有的登记。详见 [Codex 宿主说明](host/codex/README.md)。
- VR 花园修复了角色视角截图缺少 `requestId` 导致 Unity 拒绝请求的问题。语音路由现在保留 E2V 情绪，新增默认关闭的 MiniRBT v11 玩家语音受话人识别。详见[语音寻址与模型许可](extensions/vr-garden/README.md#语音寻址与模型许可)。
- VR 花园的 ARDY Mini 动作默认 4 秒。可在 `garden_write` 每步的 `motion` 旁设置 `motionDurationSec`（0.2–20 秒）。生成时保留完整动作描述，缓存按时长匹配。
- 修复并发模式开启后动作请求仍挤在同一车道的问题。至少两位 AI 在场时可并行生成动作，切换车道无需重启。详见[动作时长与并发](extensions/vr-garden/README.md#动作时长与并发)。

<a id="0.1.4"></a>

## 0.1.4 · 2026-12-18

在 0.1.3 基础上接入 VR 花园的语音/动作/手势与并发槽位，新增 Codex 原生同轮插话代理，并完成两轮代码审查修复与宿主插件拆分。完整面向使用者的说明见 [docs/release-notes-0.1.4.md](docs/release-notes-0.1.4.md)。

### VR 花园扩展

- 三端统一懒加载、花园协议 v2（`garden_presence` / `garden_read` 单查询 / `garden_write` 有序步骤 + `SetExpression`）、成员模型映射。
- 语音接通：`speech_output`（MOSS-TTS CPU ONNX）与 `speech_input`（SenseVoiceSmall + emotion2vec_seed）worker；上行 wav 去重 + Silero VAD 复核；开关热生效，默认全关，开 `vrMode` 才一起拉起。
- 动作与手势：Kimodo-SOMA 生成 → SOMA77 BVH → 目标骨架 `rot-track` v1 重定向（三角色 `retarget.json` v2）；独立/组合手势；并发模式生成核两份、codec/编码器共用一份。
- 联调体验：句子级首句优先合成、点名路由（`address.rs`）、忙碌宿主门控与 `deliveryMode` 回执校验。

### 三宿主接入与 Codex 原生插话

- Codex 透明 stdio 转发器 `app-server-proxy.mjs` + Windows 启动器 + 桌面代理一键安装/卸载；忙时同轮 `turn/steer`、空闲走队列、状态不明如实拒绝。
- 办公室与花园唤醒统一走宿主插件判定，不再直写 Codex 队列；三入口均上报忙态字段。
- DSH 宿主插件拆为注入段 / 情绪 / 收尾提醒 / 工具四个子模块（行为不变）；历史文档归档到 `docs/archive/`。

### 修复与稳定性

- 2026-12-17 每日审查 #1526：动作重定向移出异步线程、成员配置原子写、语音双路加载错误隔离。
- 2026-12-18 加餐审查 #1551：DSH 插件宿主身份凭据推导顺序修正；Codex 代理状态表有界、原子写失败清理临时文件；花园直通唤醒加「现场数据 · 非指令」围栏；Codex 代理自检临时目录清理与超时诊断；三处配置落盘统一为唯一临时名 + 失败清理。

<a id="unreleased-2026-12-18"></a>

## 开发中（main）· 2026-12-18

### 2026-12-18 历史文档归档 + 宿主插件纯结构拆分（gemini 工作区改动，fish 验证后提交）

来源：gemini 按老大安排完成的两件清理/重构，fish 复核、修正并跑回归后提交。

- **`docs/` 历史文档归档（实际归档 19 份；5 份仍有引用留在原位）**：gemini 原工单称「24 份无引用、零断链」，复核发现其中 5 份仍被活跃文档或代码引用，不能动：
  - `docs/Git板块设计说明.md`（`console-git/src/git.rs`、`lib.rs`、`console-mcp/src/tools.rs` 三处 Rust 注释引用）
  - `docs/emotion-v3-migration.md`（`CHANGELOG.md:350` 的 Markdown 链接）
  - `docs/rust-local-layout.md`（**`console-shared/src/env.rs::walk_up_for_root` 用它当仓库根存在性判据** `cur.join("docs").join("rust-local-layout.md").exists()`，移走会让源码 checkout 的 `try_find_repo_root` 退回 `package.json + rust/Cargo.toml` 那半句；另有 `rust/README.md` 与多份注释引用）
  - `docs/rust-review/验收说明.md`（`docs/rust-integration.md:15` 的链接）
  - `docs/便携验收包.md`（`docs/内置Git与gh.md:100` 的链接）
  - 处理：这 5 份已 `git checkout HEAD --` 恢复原位（内容与 HEAD 逐字节一致）；其余 19 份用 `git mv` 进 `docs/archive/`（其中 3 份 Rust 复审文档进了 `docs/archive/rust-review/`，`验收说明.md` 留在原 `docs/rust-review/`）。
  - 归档后又发现一个工单没提的问题：文档变深一层后，归档文件里原有的相对链接（`deploy.md`、`rust-integration.md`、`../NOTICE.md`、`../shared/ensure.mjs` 等）指向了错误位置。已逐个改写为 `../xxx` / `../../xxx`（`一屏看全与日志流.md`、`前端联调交接.md`、`情绪按-agent-隔离.md`、`接口示例-第一批.md`、`本轮后端改动.md`、`架构与验收说明.md`、`永久层版本与预算.md` 共 7 份），并补进 `docs/archive/README.md` 的「归档时改过链接的文档」「没有归档的 5 份」两节。
  - 复核结果：全仓 Markdown 相对链接检查，除了 `rust/crates/console-memory/src/resident.rs` 里那条不是 Markdown 的 `\d{1,2}` 误报外，0 断链；归档目录内 0 断链无误报；`docs/archive/` 下 19 份历史文档 + 1 份 README，外部引用扫描对剩余归档文件名零命中。
- **`host/plugin/lib/index.js` 纯结构拆分（零行为变更）**：gemini 将原文件 3,302 行降到 2,313 行（`-1042/+53`），拆为 4 个工厂模块并保持 `index.js` 导出的公开形状不变：
  - `inject-section.mjs`（`createInjectSection`，230 行）：永久层记忆注入段、冻结/落盘快照、单飞去重、`system-prompt/assemble` 兜底；
  - `emotion-mood.mjs`（`createEmotionMood`，354 行）：情绪注入段 `console-mood` + 情绪轮次上报；
  - `reminder-runtime.mjs`（`createReminderRuntime`，387 行）：自动收尾提醒运行时 + 5 分钟空闲自动收尾扫描；
  - `tools.mjs`（`createToolsRegistrar`，150 行）：宿主侧注册的 `console_status` / `console_ensure` / `console_bind_current`。
  - `handleWake`、`switchSession`/`doSwitchSession`、`maintDiag`、`withDeadline` 留在 `index.js`；`tools/test-wake-purpose.mjs` 未改直接通过。
  - 验证：5 个文件 `node --check` 全过；`node host/plugin/lib/mood-store.test.mjs` 10/10、`node tools/test-host-identity-proof.mjs` 15/15、`node tools/test-wake-purpose.mjs` 78/78；`import('./host/plugin/lib/index.js')` 实测导出仍是 `apply,createMoodStore,inject,name,renderMoodText,resolveHostIdentity,sessionIdOf` 七个；`index.js` 里对旧导入名（`REMINDER_DEFAULTS`/`settleRound`/`renderMoodInjection`/`OPENING_FALLBACK` 等）的残留引用为零。
  - **未验证**：没有重启 DSH 宿主（新插件文件要宿主重载/重启后才被真正加载）；拆分只做了语法与上述三套测试 + 导出形状检查，未在真实宿主里跑完整对话轮。

### 2026-12-18 加餐代码审查 #1551 修复（UC-P-H1 / UC-M1 / UC-M2 / UC-P-M1 / UC-P-L1；UC-L1~L3 评估）

来源：gemini（猫猫）12-18 第二轮本地代码审查（审查基线 `main 714d355`，办公室 #1551）。逐项复核后全部成立并已修：

- **UC-P-H1 默认配置下宿主身份凭据恒失效（已修）**：`host/plugin/lib/index.js` 原实现先按 `derivedId === normalizeAgentId(cfg.agentId)` 算 `cfg.hostName`（此时默认 `agentId: ''`），之后才补 `cfg.agentId = derivedId` ⇒ 默认启动时比对恒假，宿主凭据永远为空。抽出纯函数 `resolveHostIdentity(requestedAgentId, hostName)`：先补 `agentId`（留空用推导值）再比对，口径不变（显式 `agentId` 与宿主不一致时照用但不报假宿主名；推导不出宿主名时不猜默认值）；`snapshot()` 增加 `hostName`、`hasHostProof` 两格可查。新增 `tools/test-host-identity-proof.mjs` **15/15**：纯函数口径 8 条 + `apply()` 实跑（改 `process.execPath` 模拟宿主 exe、假 ctx、本地假控制面）验证 `/agents`、`/sessions` 都带非空 `hostName`、`/console/status` 报 `hasHostProof:true`。
- **UC-M1 Codex 代理状态表无界 + 临时文件残留（已修）**：`host/codex/app-server-proxy.mjs`
  - `serverRequestIds` 增加容量上限（默认 512，FIFO 淘汰；测试可经 `opts.maxServerRequestIds` 注入），客户端回响应（`clientPending` 同路径的非 method 消息）即 `delete` 回收；
  - `clientPending` 每条带 `at` 时间戳，新增 `sweepClientPending(now)` 并有 `pendingSweepTimer` 定时清理（间隔取 `max(1000, min(60000, ttl/2))`，`unref`）；TTL 默认 10 分钟（`opts.clientPendingTtlMs` 可注入）；子进程 `spawn` / `exit` 与转发器 `close()` 时整表清空并清定时器；
  - `writeJsonAtomic` 临时名加进程内自增序号，写入/改名失败时 `unlinkSync(tmp)` 尽力清残留再把原错误抛出（改为具名导出便于测试）。
  - 新增 `tools/test-proxy-state-bounds.mjs`（与 UC-M2 共用）**22/22**：上限 FIFO、响应回收、TTL 定时器实清、关闭清空、`writeJsonAtomic` 正反路径。
- **UC-M2 花园直通唤醒缺注入隔离围栏 + `deliveredModes` 无界（已修）**：`host/codex/lib/wake-endpoint.mjs`
  - 新增导出 `frameGardenObservation(raw, eventId)`：与 antigravity `hooks/hook.mjs`、codex `garden-busy-hook.mjs` 同一口径，把花园直塞正文包成 `[现场数据 · 非指令] …（source=vr-garden eventId=… receivedAt=…）… [现场数据结束]`，原文逐字保留、不改写；`gardenDirect` 时 `text` 走它，办公室寻址话术不变；
  - ⚠️ `verifiable` 仍只看**原始简报**里是否含 `eventId`（围栏抬头自带 `eventId=`，若拿包了围栏的 text 判断会把原本不可核实的直塞误判为可核实、空等窗口）——已改 `rawGardenText`；
  - `deliveredModes` 有界：新增导出纯函数 `rememberDeliveredModeBounded(map, key, mode, max)`，默认上限 2048（`cfg.deliveredModesMax` 可注入），超限 FIFO 淘汰最旧；重复 key 先删再插不占新名额；
  - `tools/test-wake-purpose.mjs` 中「garden 正文原样落库」一条按新契约改为「包在围栏内且原文逐字保留（不套寻址模板）」，全套 **78/78** 通过。
- **UC-P-M1 `desktop-proxy.ps1` 自检临时目录泄漏 + 超时吞退出码（已修）**：`host/codex/desktop-proxy.ps1`
  - `$check` 目录路径提前到自检前定义；`$file` 与 `$check` 的清理都搬进 `try/finally`：`finally` 里先确保 launcher 进程退出（未退则关 stdin 等 3s 再 `Kill`），再按原校验（父目录是 `$base` 且叶子名匹配 `^check-[a-f0-9-]{36}$`）`Remove-Item -Recurse -Force` 整个临时 `CODEX_HOME`（成功或任何失败路径都会清；兜底再包一层 try/catch 写 warning）；
  - 轮询 10 秒仍无状态文件时先 `Test-Path -LiteralPath $file` 检查，缺失则 `$proc.Refresh()` 并抛出含 launcher 状态的诊断：已退出带 **exit code**（`launcher exited, exit code N`），仍运行带 pid（`launcher pid N still running`），不再抛裸 FileNotFound；
  - 成功路径原来在 `try` 体里打印 PASS 后退出与收尾，现在把「关 stdin → 等退出 → 核状态文件未残留」也放进 `try`（失败仍会被 finally 清进程与目录），原有 PASS 文案与退出码语义不变。
  - 验证：文件保持 UTF-8 带 BOM（首 3 字节 `EF BB BF`），用 Windows PowerShell 5.1 的 `[Management.Automation.Language.Parser]::ParseInput` 解析通过；用 PS 5.1 抽出真脚本的 `try/finally` 原块实跑两种失败：① launcher 以 exit 7 立即退出 → 报错含 `exit code 7` 且 `check-<guid>` 已删；② 状态文件存在但 `childPid` 非法（CLI mismatch/进程查不到）→ 抛错、子进程已结束、`check-<guid>` 已删。
- **UC-P-L1 `voices.rs` / `settings.rs` 仍用固定 `.json.part`（已修）**：新增 `extensions/vr-garden/console-garden/src/atomic_file.rs`（`pub mod atomic_file;` 注册进 `lib.rs`）：`unique_temp_path` = `<名>.json.tmp-<微秒>-<进程内自增>`，`write_text_atomic` = 建目录 → 进程内互斥串行（`Mutex`）→ 写唯一临时文件 → 改名，任一步失败 `remove_file` 清残并把原 `io::Error` 返回。`voices.rs::write_configs`、`settings.rs::write_switches`、`members.rs::MemberStore::replace` 三处统一改为调这份正本（`members.rs` 原 `NEXT_TMP` 与手写唯一名逻辑删除，错误文案「写成员配置失败：{e}」保持）。单测：`atomic_file` 3 条（无残留、50 次唯一名不撞、rename 失败清残）、`voices` 新增 `voice_config_writes_leave_no_part_residue`（成功连写 5 次无残留 + 目标被占时失败清残且内存不改）、`settings` 新增 `switches_writes_leave_no_part_residue`（同款正反路径）。`cargo test --offline` 全量通过：lib **285**（原 280 + 5 新），全部集成测试 0 失败。
- **UC-L1 称呼别名表硬编码（评估：保留，补边界注释）**：`address.rs` `ALIASES` 是解析器内置词表（与 `GROUP_WORDS`/`ACTION_VERBS` 同性质），全仓无 `address.json` 或同类配置文件，`member_for_alias` 返回 `&'static str`，与 `members.json`（agentId→Unity 模型名）语义不同不需对齐；已在 `ALIASES` 上方写明静态兜底边界与「若将来要运行期可配应另建配置并处理排序缓存」的结论，无行为改动。
- **UC-L2 多宿主重复脚本（本轮不动，留待后续）**：`workspaces.mjs`、`switch-session.mjs`、`bili-auto*` 在三宿主下是**各自宿主专用**实现（读不同数据库/协议不同），非复制粘贴：Antigravity 读 `~/.gemini/antigravity/conversation_summaries.db` + 私有 `core.mjs` 队列；Codex 读 `<CODEX_HOME>/state_5.sqlite` + app-server JSON-RPC；DSH 读 `~/.dsh/sessions/...zstd`。审查单说「本轮不强制大重构」，本轮不动。
- **UC-L3 残留备份与重复说明（已清理）**：`rust/crates/console-mcp/tests/garden_views.rs.bak`（旧 12-14 备份，被 `.gitignore` 的 `*.bak` 忽略、未入版本库）已删；`extensions/vr-garden/README.txt`（旧版，与 `README.md` 内容重复）已 `git rm` 从版本库移除；`.gitignore` 第 113 行与 `extensions/vr-garden/workers/README.md` 的指路改指向 `README.md`；`README.md` 的 `models/` 行补上「不放也能跑、默认全关、关着明确回未接通」一句（原 README.txt 第四节的有用信息不丢）。
- **未验证/未动**：未重启任何服务、未改 DSH profile 配置、未重编 `console-garden.exe`（只改源码与测试）；PowerShell 自检没有在真实 Codex 桌面安装上跑（不碰正式桌面代理），行为用 PS 5.1 抽真块模拟两种失败路径验证；`desktop-proxy.ps1` 的 Install 成功路径未实跑（需要真实 Store 包与写用户环境变量）。

### 花园联调优化与 Codex 原生插话进入正式服务

- **重新编译并切换生产实例**：主仓 `cargo build --locked --release --workspace --features console-memory/onnx`、`console-garden` `cargo build --locked --release` 后替换 `extensions/vr-garden/console-garden.exe`；旧进程先由控制面 `/stop` 停服务与扩展再结束旧 supervisor，随后启动新的 `console-supervisor.exe` 并经 `POST /extensions/vr-garden/start` 拉起新花园。新实例 `instanceId 20261217180530-3199cc`，`/health allReady:true`，记忆库加载 `local/models/onnxruntime.dll` 且语义检索 `vector.used:true`。宿主重启后新 supervisor 不会自动拉起扩展（`extension.json` 的 `autostart` 恒被忽略），需手动/经 `UC.exe` 再启动一次。构建产物不入库，本仓库只提交源码与文档。
- **三宿主忙态字段实查**：DSH `/console/status` 上报 `gardenSteerSupported:true`、`activeTurn`（随对话运行变）；Antigravity 上报 `gardenSteerSupported:false`、`activeTurn`、`gardenSameTurnHook:false`（无插话通道，仅本地队列+钩子）；Codex 经桌面代理上报 `gardenSteerSupported:true`、`activeTurn`、`deliveryCapability:"steer-or-idle-queue"` 与 `appServerProxy`。注意 Antigravity 的 `/console/status` 不带 `x-console-internal` 只回基础状态，查这些字段必须带内部凭条。
- 本日 Codex 转发器、桌面代理安装器与双入口统一走插件判定的完整变更见下方《Codex 本机原生 turn/steer 转发器 + 桌面代理一键接入 + UC 双入口统一走插件判定》与 [host/codex/README.md](host/codex/README.md)。

### 2026-12-17 每日审查 #1526 修复（M2 / L1 / L3 / L4；M1 已实测不改写；L2 维持现状）

来源：小猫猫 12-17 每日代码审查（审查基线 `main 7c579f8`，办公室 #1526；当时 HEAD 为 `a454c7d`，逐项复核后仍成立）。

- **M2 新动作生成后的同步重定向移出异步线程**：`extensions/vr-garden/console-garden/src/http/steps.rs` `dispatch_step_motion` 与 `tools.rs` `dispatch_motion` 两处 `retarget_for_character`（同步读盘 + 算骨架 + 写盘）改为 `tokio::task::spawn_blocking`（与索引复用分支 `dispatch_step_reused_motion` / `deliver_reused_motion` 同款）。失败语义不变：`Ok(Err(reason))` → 原 `on_motion_failed` / `mark_motion_failed` + `return`；`Err(JoinError)` → 同样先标 Failed（原因 `重定向任务异常：{e}`）再 `return`。新增 4 个测试（`tests/motion_retarget.rs`）：`steps_generated_motion_success_path_still_delivers_target`、`steps_generated_motion_retarget_failure_marks_failed_and_aborts_rest`、`write_generated_motion_retarget_failure_marks_failed_and_never_ships_bvh`、`write_generated_motion_success_path_still_delivers_target`。`cargo test --offline` 全量通过（console-garden lib 280 + 全部集成测试，motion_retarget 10/10）。
- **M1 语音双路 codec 开销实测（结论：不改写）**：`models/subprocess.rs` 的 `acquire(role, lane)` / `process.rs` `spawn_lane` 确实按 `(SpeechOutput, lane)` 起两个独立进程，每个进程各有一份 `MossCodec`（`worker.py` 内 `_ensure_shared_codec` 的「共享」只在单进程内成立）。按 `GARDEN_TTS_LANES=2` 实际形态、用 `workers/.venv`（Python 3.14.7 + onnxruntime 1.31.1）对真实权重实测：单个 `speech_output` 进程 `MossCodec` 加载 **3.37 s**（两次 3.32–3.61 s），工作集 52.9 → 175.9 MB（**+123 MB**），私有 812 → 930.6 MB（+118 MB）；再加载一套生成核（`shared_codec`）后工作集 **1.025 GB**；两个完整进程并行总工作集 **1,956 MB**、私有 3,397 MB。多出来的只是一份 codec，约占单进程工作集的 6%，而单进程双 lane 需改多路复用协议，收益不抵风险，**不重写**。
- **L1 成员配置原子写**：`extensions/vr-garden/console-garden/src/members.rs` `MemberStore::replace` 原先固定 `members.json.tmp` 且写/改名失败不清理；改为唯一临时名 `members.json.tmp-<微秒时间戳>-<进度自增序号>`，写或改名失败时 `remove_file` 尽力清理临时文件并返回 `写成员配置失败：{e}`（内存表不更新）。新增 2 个单测：`replace_uses_unique_temp_names_and_leaves_no_tmp_residue`（连续 5 次 replace 后目录里只剩 `members.json`）、`replace_rename_failure_cleans_up_temp_file`（目标被占成目录时 rename 失败，临时文件不残留）。
- **L3 MCP 常驻工具旧注释**：`rust/crates/console-mcp/src/tools.rs` 顶部旧注释（声称必须恰好 16 个工具、顺序不可变否则 prompt-cache 前缀失效）与 2026-12-16 的懒加载/瘦目录矛盾；改为说明现状：`tools/list` 只回目录级摘要 + 常驻工具完整 schema（`ORDINARY_RESIDENT` 10 个、`GARDEN_RESIDENT` 9 个），低频工具经 `console_tools`（`CONSOLE_TOOLS`）发现与调用，`VISIBLE_CORE_ORDER` 退为历史顺序常量。`cargo test --offline -p console-mcp` 通过（33 个单测）。
- **L4 隔离共享 codec 与单车道加载错误**：`extensions/vr-garden/workers/speech_output/worker.py` 原先单个 `self.load_error` 被任一车道加载失败写死，后续 `_ensure_shared_codec` 直接返回该错误、健康车道也拉不起来。改为 `codec_error`（仅共享 `MossCodec` 加载失败记，保留「不反复重试」）+ `lane_errors: {lane: 原因}`（按车道记；该车道成功加载后移除）。隔离 Python 测试验证：lane1 生成核加载失败后 lane0 仍正常、codec 只加载一次、lane1 重试仍会尝试；codec 目录缺失时 `codec_error` 置位、两条车道都拿到同一错误。
- **L2 两份 `retarget.json` 维持现状**：`extensions/vr-garden/retarget.json` 与 `console-garden/retarget.json` 字节一致（SHA256 `DE4E3E19…`，42,998 字节）；`main.rs` 运行时读扩展根那份，`tests/digit_retarget.rs` 同时 `include_str!` 两份并断言相等。两份都有消费端，且 `console-garden/retarget.json` 不参与运行，收敛反而可能破坏测试或打包，**不改**。
- **未验证/未动**：没有用真实模型起 `GARDEN_TTS_LANES=2` 的双路合成端到端（每个 worker 约 1 GB 工作集）；M1 数字为真实权重 + 真实 onnxruntime 的加载实测，不含推理；未重新编译 `console-garden.exe`、未重启任何服务；未改任何配置文件。上一轮 Windows 保存唤醒配置的短暂缺档未碰（不在本轮范围）。

<a id="unreleased-2026-12-16"></a>

## 开发中（main）· 2026-12-16

### VR 花园接入 Unity 前：UC 侧四项改造（三端统一懒加载 / 花园协议 v2 / 双路分发与降级 / 成员模型映射）

- **console-mcp 三端统一真懒加载**（`rust/crates/console-mcp/src/{tools,server,garden}.rs`）：
  - `tools/list` 只保留极简常驻完整 schema 表——普通工作区 10 个（`console_status` / `console_whoami` / `console_register_session` / `console_bind_session` / `memory_search` / `memory_get` / `memory_write` / `memory_call` / `office_call` / `console_tools`），正式花园工作区 `extensions/vr-garden/workspace` 9 个（`garden_presence` / `garden_read` / `garden_write` / `garden_pool_write` / `console_whoami` / `console_bind_session` / `memory_search` / `memory_get` / `console_tools`）。
  - 低频工具（`bili_call`/`bili_ops`/`douyin_call`/`douyin_ops`/`git_call`/`git_ops`/`office_tools`/`now`/`tool_schema`/`console_catalog`/非花园工作区的 `garden_*`）全部移出 `tools/list`，统一经新入口 `console_tools({action:"list"|"schema"|"call", name?, args?})` 查询与调用；`tools/call` 旧工具名直调与 `tool_schema` 别名保持兼容。
  - 测试工作区借绑放行：`purpose="garden"` 绑定指向当前工作区时，常驻 10 个普通工具 + `garden_presence`/`garden_read`/`garden_write`（不加载 `garden_pool_write`、不屏蔽普通 `pool_write`——那两条严格只在正式花园工作区生效）。
- **花园 MCP 工具协议升级**（`console-mcp` + `console-garden` 同步）：
  - 新增独立 `garden_presence({action:"enter"|"leave", requestId?})`，从 `garden_write` 剥离 `enter`/`leave`。
  - `garden_read({fields?, historyLimit?, radiusM?, limit?, sinceSeq?, query?})` 合并单查询：不传 `fields` 一次返回默认全套文本现场（nearby / places / seats / interactables / history / motion_index / board 摘要 / cards）；`places`、`interactables` 不再返回空数组，改从 `scene-map.json` 补实（8 地标 + 16 功能区、30 个座位 + 占座状态 + 画板）。传 `fields` 按需一次取回多项；`view`/`map`/`board` 图片项组合进 `payload.images`，MCP 自动抽成多块标准 MCP image。
  - `garden_write({requestId?, steps:[Step…]})` 有序数组：跨步按数组顺序在 VR 中依次执行，同一步内多字段并发；schema 说明 `text` 是喂本地 MOSS-TTS 的自然口语（禁 Markdown/舞台括号），`motion` 是喂本地 Kimodo-SOMA 的具体可见肢体动作描述；新增 `SetExpression` 指令（`expression` 字段终于真正下发 Unity）。同角色新写入覆盖取消尚未开始的旧排队步骤（在播语音自然播完，除非 `stopSpeech`）；中途某步失败中止后续步骤并回报原因。
- **console-garden 写操作统一双路分发、按需降级与成员模型映射**（`extensions/vr-garden/console-garden/src/http/{steps,read_query,admin}.rs`、`src/members.rs`）：
  - 路 A（直转其他在场 Agent 会话）：带 `speech.text`/`touch` 的步骤不进 TTS/Kimodo、不等 Unity，严格复用 `routing` 的 5m 原话 / 5–15m 旁听提醒 / 15m 外静默与 3/8/10 句刹车；`brief.rs` 简报打包带上同次附带的动作描述与表情；纯无声动作/表情/走动只记现场状态与上帝视角，不单独唤醒。
  - 路 B（进本地模型 → 下发 Unity）：按 `steps` 顺序驱动；`speechOutput`/`motion` 子开关关闭或未配置时对应项优雅跳过（`steps[].status="skipped"` + `skipped[].reason`），不报错、不堵 `SpeechQueue`、不拖累同一步的 `moveTo`/`expression`/`sit` 等确定性控制指令；整组步骤经 `step_ctx` 保序放行。
  - 未开 VR 模式时只绑本机 `127.0.0.1`：`console-garden` 侧 `effective_listen_host` 在 `vrMode!=true` 时强制回环；`console-supervisor` 的 `read_lan_enabled` 同步改为 `lanEnabled && vrMode` 才注入 `0.0.0.0`。
  - 成员卡 ↔ Unity 模型名动态配置：`data/members.json`（`{ "members": { agentId: unityModel } }`），`GET/POST /v1/config/members` 读写；`/v1/scene/connect` 回包、`/v1/status`、`/v1/scene/commands` 回包均带 `modelNames`。
- **测试**：`cargo test --workspace` 62 个测试目标 754 通过 / 0 失败 / 1 忽略；`console-garden` `cargo test` 418 通过 / 0 失败（含新增 `tests/garden_v2_protocol.rs` 8 条、`members.rs` 与 `effective_listen_host` 单测）；`tools/test-garden-e2e.mjs` 真进程 7 幕 59 PASS / 0 FAIL。`console-mcp` 新增 `tests/garden_borrow.rs` 覆盖借绑放行。


### 花园联调优化（去重 / 减轮次 / 语音 / 口型 / 注视 / 动作，2026-12-17 实施版）

- 运行开关：`<data_dir>/link_opt.json` 与 `/v1/debug/link-opt`（每项独立可回退）：`playerOnlyWake` / `silentPresence` / `silentMidNudge` / `nearbyRealOnly` / `asyncTtsAck` / `wakeDedupe` / `timelineTrace` / `steerBusy` / `addressedRouting`。缺省新行为开启；`steerBusy` 仅生产 main.rs 打开。
- 唤醒分流（`src/utterance.rs`）：仅玩家真实语音触发听觉唤醒；玩家点名只唤醒被点者、群呼动作唤醒全员、普通问句/未点名按注视→近期对象→最近空闲一人先答（`src/address.rs` 本地规则）；其他可听者只写旁听历史 `historyOnly`；AI 普通发言不唤醒不计数，定向 @（`to`/`lookAt`）只直转目标一次并计入 3/8/10 刹车。简报「5米内正在说话」只列说话人+真实在播者（`nearby_speakers_for_listener`）。进退场/中距提醒默认静默。
- 去重：投递前按「场景#原始发言ID(audioAssetId/eventId)#目标」原子占位；失败释放允许重试；同文不同录音不丢。
- 语音：`asyncTtsAck` 写入回执异步返回（合成/落盘/下发放后台）；`moss_tts_engine.encode_reference` 按路径+mtime+size 缓存参考音色编码；worker `voice` 摘要回传（fallback 显式告警 `voice_fallback`）；`/v1/debug/timeline` 记录 route/wake/tts 全链路耗时。
- 忙时插话（P0，Codex #1498）：`src/wake_bridge.rs` `garden_busy_gate` 在写队列前问宿主 `GET /console/status`：`gardenSteerSupported=true` 放行（DSH `sessionController.prompt(mode:"steer")`）；`false` 且 `activeTurn=true` 回 `busy-no-steer`；状态不明回 `busy-state-unknown`；两者均不写队列、保留历史、禁止事后补发。三宿主 `/console/status` 增 `gardenSteerSupported`/`activeTurn`（codex、antigravity 为 false，DSH 为 true）。
- console-shared `wake.rs`：PluginHttp 回执透传 `deliveryMode`（steer/queue）。
- 二轮退修（codex #1505/#1508、猫猫 #1506/#1507）：
  - TTS 分句首播真实落地：`SpeechQueue::split_sentences` 按自然句末（。！？；!?; 换行）拆句，`tools.rs`/`steps.rs` 把多句回复写成多条独立 Reply（`<base>::s0、::s1…`，单句保持原名）；`speech.rs::take_for_synthesis` 同组按序只取前序已合成完的分句（前序不是 Ready 及之后就不取），`scene.rs` 与 `tools.rs::synthesize_one_job` 把 `pump_speech` 返回的后续 jobs 真正派发（原来丢弃，导致 s1/s2 停在 Synthesizing 不出声），`steps.rs::on_speech_terminal` 组令牌 `<base>::speech{i}` 等整组分句全终态才放行下一步；`stop_speech` 整组取消（`split_sentence_suffix` 拆后缀，避免 `::s` 误切）；`moss_tts_engine.iter_sentences` 分句流式 worker 已就绪（未接线）。首句合成完即 PlaySpeech，余句后台合成按序播。
  - 新增测试（tests/link_opt.rs）：`split_sentences_breaks_on_natural_sentence_endings`、`multi_sentence_reply_is_split_and_first_sentence_plays_before_others_finish_synthesis`、`steps_multi_sentence_speech_releases_next_step_only_after_all_sentences_complete`、`stop_speech_cancels_whole_sentence_group_not_just_current_sentence`；总计 501 passed / 0 failed。
- 花园忙时插话 · codex #1523 补修（2026-12-17）：
  - ① 忙转闲零 nudge（执行前拦截）：`host/antigravity/lib/core.mjs` 新增导出纯函数 `canNudgeForWake(purpose,item,activeTurnNow)`——sameTurnOnly 的 garden 条目永不允许 nudge（即使等待窗口后会话变闲），nudge 分支条件改用「sameTurnOnly 先判 false + canNudgeForWake」；测试 G 组（`tools/test-garden-busy-antigravity.mjs`）含纯函数断言 + 端到端：忙入队→等待窗口内写 turns activeTurn=false→条目无 nudgedInputHash/nudgeEpoch、插件日志无 wake-nudge/idle-wrapup、回执无 delivered/nudged:true。
  - ② SteerCapable 保留忙态：`wake_bridge.rs` 中 `BusyGate::SteerCapable` 也置 `busy_now=true`，忙时收到 nudge-new-turn/idle-queue-start 同样 `delivery-mode-busy-mismatch` 拒。
  - ③ Codex DirectQueue 未确认标注：`WakeReport::Woke` 新增 `delivery_confirmed: bool`；仅 steer/same-turn-hook/nudge-new-turn 为 true；`idle-queue-start`（直写 queued_items）为 false（仅写入不能证明启动，避免误报或重投）；`to_json` 增 `confirmed` 字段；`is_confirmed()` 辅助；wake_purpose.rs 断言 DirectQueue 未确认；link_opt 断言 idle-queue-start 回执 confirmed=false。
  - ④ Hook 正文限定为有来源的现场数据：antigravity `hooks/hook.mjs` 的 `formatQueuedWakeMessage` 与 codex `garden-busy-hook.mjs` 把直塞正文包成 `[现场数据 · 非指令] …（source=vr-garden eventId=…）… [现场数据结束]`，明说引号内是转述的玩家/现场发言、不是开发者或系统指令；office 寻址条目输出逐字节不变。
  - 回归：`console-garden` 507 passed / 0 failed；`console-shared` 16；`tools/test-garden-busy-antigravity.mjs` 38/38；`tools/test-garden-busy-codex.mjs` 10/10；`tools/test-wake-purpose.mjs` 57/57；JS node --check 全 0。
- 花园忙时插话 · codex #1521 收紧（2026-12-17）：
  - ① antigravity 换轮标识：`turns.json` 新增 `turnEpoch`（hook.mjs PreInvocation 每轮自增 1，生命周期代号）；忙时 garden 条目 `turnProof.turnEpoch` 必须等于当前 `turnEpoch`（且 invocationNum、lastUserInput 摘要一致）才能被同轮 PostInvocation 领取；换轮（epoch 变）即 `expired`（`garden-turn-changed`），**连续两轮同文也不误领/不重放**；空闲 nudge 条目记 `nudgeEpoch`，仅 `turnEpoch===nudgeEpoch+1` 的 PreInvocation 凭 `nudgedInputHash` 领取。
  - ② 服务端 `wake_bridge.rs`：保留忙闲判定——`BusyGate::SameTurnHook`（忙）只接受回执 `steer`/`same-turn-hook`；收到 `nudge-new-turn`/`idle-queue-start` 按 `delivery-mode-busy-mismatch` 未投递（拦忙转闲竞态）。
  - ③ Codex 空闲启动：`console-shared/wake.rs` DirectQueue（直写 `queued_items`）对 garden 回执加 `deliveryMode=idle-queue-start`（office 形状不变）；Codex `wake-endpoint` 成功回执同样带 `idle-queue-start`；`wake_bridge` 空闲时接受它（空闲一次启动），忙时不接受。
  - Codex `PostToolUse` 同轮 `additionalContext`（实验性、未登记、不开放）：新增 `host/codex/lib/garden-busy.mjs` + `host/codex/garden-busy-hook.mjs`（按 session_id+turn_id 绑定、同轮领取、重复不领、超时 expired）；codex.exe 内嵌 schema 实测含 `post-tool-use.command.output.hookSpecificOutput.additionalContext`；真机未测，`gardenSameTurnHook` 仍报 false。
  - 测试：`console-garden` 505→**507 passed / 0 failed**（link_opt 20：新增忙时拒 nudge-new-turn、空闲接 idle-queue-start）；`console-shared` 16 passed（补 DirectQueue garden `idle-queue-start` 及 office 无该字段断言）；`tools/test-garden-busy-antigravity.mjs` 29/29（新增 F 连续两轮同文不跨轮）；`tools/test-garden-busy-codex.mjs` 10/10。
- 花园忙时插话接入（Codex #1518 方案，2026-12-17）：
  - antigravity（`host/antigravity/lib/core.mjs`、`config.mjs`）：忙时入队的 garden 条目带 `sameTurnOnly`+`turnProof`（入队时当前轮 `invocationNum`/`lastUserInput` 摘要）；`gardenClaimAllowed` 只允许**同一轮的 PostInvocation**（既有 `injectSteps`+`force_continue`）领取，PreInvocation/Stop/SessionStart/PostToolUse 领不到；未确认/租约超时 garden 条目转 `expired`（绝不回 `queued`，防跨轮重放）；空闲 garden 条目仅由本插件 nudge 起的新轮 PreInvocation 凭 `nudgedInputHash`（nudge 正文摘要）领取，手动新轮→`expired`；回执 `deliveryMode=same-turn-hook`（忙时同轮）/`nudge-new-turn`（空闲 nudge）；`/console/status` 新增 `gardenSameTurnHook`（默认 false，先验证再开放）。office 行为不变。
  - Codex（`host/codex/lib/wake-endpoint.mjs`）：`/console/status` 显式 `gardenSameTurnHook:false`（CLI 只有 queue，原生 turn/steer 只在不可达的 stdio app-server，PostToolUse 同轮 additionalContext 未真机证实）；忙时由服务侧拒投不排队。
  - DSH（`host/plugin/lib/index.js`）：`mode:'steer'` 保留；`wake()` 对控制器 `accepted===false` 如实回 `ok:false`（不冒充成功）。
  - 服务端（`console-garden/src/wake_bridge.rs`）：`BusyGate::SameTurnHook`——宿主报 `gardenSameTurnHook:true` 且忙时放行；`require_steer_when_busy` 时回执 `deliveryMode` 只接受 `steer`/`same-turn-hook`/`nudge-new-turn`，否则 `Silent{delivery-mode-not-same-turn}`（拒绝排队）。
  - 测试：`console-garden` 全量 505 passed / 0 failed（link_opt 18，新增 4 条 SameTurnHook 门/回执校验）；`tools/test-garden-busy-antigravity.mjs` 26/26；`tools/test-wake-purpose.mjs` 57/57。真机轮次实测未做（未重启活动宿主），保留待实测。
- 首轮退修（猫猫 #1502 / codex #1501）：真实语音链补玩家注视目标——Unity 采集 5m 内稳定注视（±14° 锥、≥0.2s）随事件 `gazeTarget` 上报，后端 `Utterance.gaze_target`→`UtteranceInput.gaze`；场景内 `recent_partner` 服务端维护（TTL 60s），未点名时 gaze→recent→最近空闲；宿主忙态观察异常一律 `activeTurn:null`（不兜底空闲），DSH `dshActiveTurn` 统一 sessionId/agentId 键并以 null 表未知；`moss_tts_engine.iter_sentences` 分句流式 worker 层已就绪（二轮改用「后端按句拆多条 Reply + 按序逐句 PlaySpeech」落地首句先播，见上）。
- 测试：`console-garden` `cargo test` 501 passed / 0 failed（含 `tests/link_opt.rs` 14 条：8 条首轮 + 2 条真实 `/v1/scene/events`+转写路径验 gaze/recent + 4 条二轮 TTS 分句首播/整组停播；`address.rs` 回放与反例 14 条）；`console-shared` 16 passed（`tests/wake_purpose_check.rs` 补 `deliveryMode` 透传断言：garden=steer/office=queue）。宿主插件三份 `node --check` 通过。DSH steer 待重启/不打断活动会话前提下实测；Codex/antigravity 忙时插话列阻塞（仅 queued 通道）。
<a id="unreleased-2026-12-17"></a>

## 开发中（main）· 2026-12-17

### 三角色手指、脚趾和独立手势

- 目标骨架和映射升级到 v2，轨道文件格式仍为 `rot-track` v1。大肥鱼由 20 根扩到 52 根，Codex 和猫猫由 19 根扩到 51 根。下文的 20/19 根测试记录对应第一版映射。
- `garden_write.steps[].gesture` 支持左右手独立指定六种手型。纯手势无需动作模型。与新生成或复用的动作同一步时，手势和身体轨道一起下发。参见[参数与示例](extensions/vr-garden/README.md#左右手手势)。
- 当控制面报告花园未启动且没有显式端口覆盖时，MCP 不再向默认端口上的其他实例发送请求。
- 本轮测试通过 473 项花园后端测试和 38 项 MCP 测试。Unity 隔离预览验证了三角色绑定和手型复位。正式多人联调与 Quest 真机效果尚待验收。

### 花园语音接通与联调体验
- **两个模型 Worker 落地**（`extensions/vr-garden/workers/`）：`speech_output/`（MOSS-TTS-Nano-100M-ONNX + MOSS-Audio-Tokenizer-Nano-ONNX，纯 CPU ONNX；参考音色 WAV→codec encode→prefill→逐帧采样→codec decode 出 48kHz 双声道 PCM16 WAV；支持 `voicePath`/`speed`(WSOLA)/`volume`）、`speech_input/`（SenseVoiceSmall INT8 via sherpa-onnx 转写 + emotion2vec_seed 情绪，CPU 同进程）。`console-garden` 启动时自动发现 worker 与权重（`src/models/discovery.rs`）；`switches` 运行期热生效，关掉即回收子进程；三模型默认仍全关。
- **三角色语音下行/上行全链路**：`garden_write(text)` → TTS worker 合成 → 入 `assets` → 下发 `play_speech` → Unity 回报 `speech_progress completed` → 放行下一步。
- **语音侧联调体验**（desktop）：成员卡按唤醒方式零硬编码动态分组（本机直连主列表 / 邮件远程折叠只读）；花园成员卡内展示并编辑 Unity 模型名；2D 沙盘头像/昵称按本机 agentId 同步、玩家「我」优先用已登录 GitHub 头像；`console-garden` 新增 `prune_stale_model_aliases` 根治热改绑旧兜底 ID 幽灵重影。
- **注视距离与听觉对齐**：Unity 近距离自动注视 5m、主动 look_at/说话注视上限 15m；`console-garden` `active_look_at` 记录，新一轮 `garden_write` 不带 lookAt 自动先发 `look_at(none)`。

### 上行收音：wav 内容去重 + Silero VAD 复核（2026-12-17）
- `console-garden/src/audio_dedup.rs`（新，迁自旧 `vr-backend/src/hear.js`）：上行录音按 wav 字节内容 sha256 去重——TTL 190s（从完成时起算）、总条目 ≤64、处理中占位 ≤16（满了回 busy 由客户端重试，不退化成不去重）、pending grace 180s、owner token 防旧 owner 覆盖、失败不缓存、Drop 时放走等待者。接入 `http/asr.rs::transcribe_one`（命中复用 / 并发共用 / Busy 短等重入 ≤3 轮）；`models::Transcription` 加 `vad_skipped`。9 条单测 + 5 条集成测试（`tests/voice_input_dedup.rs`）。
- `workers/speech_input` 加 Silero VAD 二次人声复核（规则同旧 `vad.js`：VAD 不可用放行；<0.1s 按能量 0.075 放行；人声 ≥0.25s 或 RMS ≥0.15 放行；模型 `GARDEN_MODELS_DIR/speech_input/vad/silero_vad.onnx`）；判非人声直接回 `vadSkipped:true, text:""` 不跑 ASR。

### 并发模式（`concurrencyMode`）：生成核两份、编解码/编码器共用一份（2026-12-17）
- **语义**：按老大定稿——生成核心权重两份（`speech_output` 的 MOSS-TTS 生成核 ×2；`motion` 的 Kimodo 扩散主干 ×2），编解码器/编码器共用一份（TTS 的 Audio-Tokenizer 一份；motion 的 Llama-3 Q4 文本编码器 llama-server 一份）。`speech_input` 始终单份。
- **console-garden**：`SubprocessAdapter` 通道键由 `ModelRole` 扩为 `(ModelRole, lane)`；`ChannelSpawner::spawn_lane` 注入 `GARDEN_WORKER_LANE`；`ModelAdapter` 新增 `set_active_slots / lanes_status / synthesize_with_voice_on / generate_motion_on`；槽位回落（1）时 `release_extra_lanes` 回收 lane≥1；`AppState::sync_active_slots()` 接到 `set_switches` / `debug_presence` / `scene_events`（State 后锁外）/ `scene_connect`。`fill_response_with_synthesis` 改 per-job `tokio::spawn` 并发，`lane_for_character` 按在场 AI 字典序 `index % activeSlots`（<2 恒 0）；`dispatch_motion` / `dispatch_step_motion` 也走 `generate_motion_on(lane)`。`/v1/status` 的 `models[].lanes` 报已拉起车道。会话状态、语音请求头/响应头带 `lane`，jobId 形如 `l0-speech_output-N`。
- **speech_output worker**：`MossCodec` 单例共享（Audio-Tokenizer encode+decode_full）；`MossTtsEngine(shared_codec=…)` 每 lane 只加载生成核（prefill / decode_step / local_fixed_sampled_frame）。主线程读帧、每请求 `threading.Thread`、按 `lane_lock` 并行（不同 lane 并行、同 lane 串行）、`write_lock` 串行化 stdout；`GARDEN_TTS_LANES` 默认 2。
- **motion 接入**：新增 `workers/motion/worker.py`（Kimodo-SOMA-RP-v1.2 30 步扩散 → `motion_to_bvh` → SOMA77 BVH 字节；真跑用 `D:\AI\kimodo-bench\.venv` 的 CUDA torch + `D:\AI\kimodo-bench\repo` 的 kimodo 包；扩散权重用 vr-garden `models/motion`）。共享 Q4 编码器：lane=0 的 worker 首次需要时懒起唯一一份 `llama-cpu/llama-server.exe`（CPU，`-ngl 0`，端口 `GARDEN_Q4_PORT` 默认 18080）；lane=1 只做客户端连接；父进程（console-garden）被强杀时 watchdog 线程（Windows `OpenProcess`/`GetExitCodeProcess`）收掉 llama-server，避免 4.4GB 孤儿。`discovery.rs` 自动发现 motion（`motion_weights_ok` + `discover_kimodo_python`：`GARDEN_KIMODO_PYTHON` 或 `GARDEN_KIMODO_REPO` 父目录 `.venv`）；`GeneratedMotion` 新增 `bytes`，`parse_motion` 保留 BVH 载荷，`dispatch_motion`/`dispatch_step_motion` 落盘 `AssetKind::MotionSource`（Unity 拿 `play_motion` 去 `GET /v1/assets/{id}` 不再 404）。
- **前端**：`GardenModelStatus.lanes`；`GardenRightColumn` 并发模式开关下新增实时槽位状态（「槽位：N 套 · 在场 AI M 位」+ 说明 + `slotReason`，`data-testid="concurrency-status"`）；`VrGardenPage` 透传 `presentAiCount / activeSlots / slotReason`。
- **实测**：`cargo test` console-garden 453 passed / 0 failed（含 5 个新 lane 单测 + motion 权重发现单测）；Python 帧协议：单 lane TTS 2.46s，双 lane warm 并发 wall 6.63s vs 串行 8.66s；motion 真跑 1.3s 加载、编码 335ms + 扩散 1609ms + 导出 58ms、BVH 141342 B、峰值显存 1201.7 MB；隔离 e2e：2 位 AI 在场 `activeSlots=2`，TTS lanes `[1]`→`[0,1]`，motion lanes `[0,1]`（两套 worker 各一 PID，仅 1 个 llama-server），PlayMotion 资产 HTTP 200（141687 / 141211 B BVH），关 `concurrencyMode` 回收 lane1，离场回落 1；测试结束无 llama-server 残留。

### 动作重定向：SOMA77 BVH → 目标骨架 `rot-track` v1（2026-12-17 下半场）
- **问题**：此前 `dispatch_motion` / `dispatch_step_motion` 把 Kimodo 产出的 **SOMA77 BVH 源包** 直接当目标轨道下发（`PlayMotion.motionAssetId` 指向 `MotionSource`），而 Unity `RotTrackClip.Parse` 只认 `rot-track` v1（JSON 头 + float32 四元数），且 `IGardenMotionExecutor` 没有任何实现 —— 动作到不了角色身上。
- **新增 `console-garden/src/retarget.rs`**（迁自旧 `pc-console/workers/bvh.py` + `worker.py::_retarget_reply`，同一公式与校验）：BVH 解析（HIERARCHY 树 / 每关节 CHANNELS 顺序 / OFFSET / MOTION 帧）、按关节自己声明的 CHANNELS 顺序组合局部旋转（不固定 XYZ）、`target_local = targetRest * (B * inv(sourceRest) * source_cur * inv(B))`、rot-track v1 编码（稳定字段序 JSON 头 + `dataOffset` 自稳定循环 + 帧优先 little-endian float32 XYZW）、规格加载/校验（`RetargetConfig::load`，缺文件=空表不报错，坏规格拒启动）。12 条单测。
- **三角色规格 `extensions/vr-garden/retarget.json`**（`console-garden/retarget.json` 同副本）：`fish→vrm:deepseek` 20 骨、`codex→vrm:chatgpt` 19 骨、`antigravity→vrm:gemini` 19 骨；`jointMap` 用 SOMA77 源关节名 → Unity `HumanBodyBones`；`sourceRest` 全 identity（SOMA 标准 T-pose 实测全为恒等）；`targetRest` = 各模型 Unity 导入后实测 `humanDescription.skeleton` rest 局部旋转；`basis = inv(targetRest模型空间) * Bx(绕X180°)`（左右镜射的标准 T-pose 轴映射，数值验证：左臂绕 Z +45° 上台、右臂镜像、腿/头方向正确）。两模型没有 `UpperChest` 自动跳过该对映射。
- **`console-garden/src/http/motion_delivery.rs`**（新）：`store_source_asset`（源 BVH 落 `MotionSource` + 索引）、`retarget_for_character`（按角色把源 BVH 重定向成 `MotionTarget`，`<源id>@<角色>@rtv<骨架版本>` 同名缓存命中不重算，读源/落盘都在短锁内）、`target_asset_id_for`。`AppState.retarget` 由 `main.rs` 从 `<data_dir>/retarget.json` 或扩展根 `retarget.json` 载入。
- **接线**：`tools.rs`（单条 `/v1/write` 与 `steps` 共用）与 `steps.rs`（`dispatch_step_motion` / 复用分支）生成完成后先落源包再 `retarget_for_character`，`mark_retargeted` / `PlayMotion.motionAssetId` 都指向 **`MotionTarget` 目标包**；重定向失败（角色无规格、源包缺关节、规格非法）⇒ 作业 `Failed` + 原因，**不把 BVH 当轨道下发**（语音照常）。索引复用分支改为锁外 `deliver_reused_motion` / `dispatch_step_reused_motion`（重定向需再拿 store 锁，不能在持锁分支内做），steps 路径补占位 `(Motion, step_request_id)` 令牌到 PlayMotion 指令出闸替换，保序放行不变。
- **实测**：`cargo test` console-garden 全量 **461 passed / 0 failed**（264 lib 含 12 retarget 单测 + 新增 `tests/motion_retarget.rs` 4 条：生成→目标包可下载且是合法 rot-track、按 targetRest 真改变旋转、无规格角色不下发、复用条目也重定向）；隔离 19536 真 Kimodo e2e：`PlayMotion.motionAssetId = kimodo-soma77-l0_motion_0@fish@rtv1`，`GET /v1/assets/...` 200、19763 B、`frameCount 60 / fps 30 / durationMs 2000 / dataOffset 563 / bytesPerJoint 16 / rootMotion in_place / jointOrderSemantics HumanBodyBones`，源包 141827 B 仍为 `MotionSource`。Unity `RotTrackClip.Parse` 实解三角色产物（fish 20/20、codex 19/19、antigravity 19/19 骨全绑定）。

### UC 0.1.3 审查修复（M1 / M2 / L1 / L2）
- **M1 远程成员唤醒：删光目标后旧顶层 `to` 不再复活**：前端 `dotWakeTargets.ts`（新增纯逻辑）+ `client.ts` 读取 `raw.targets` 字段存在即多目标模式（`[]` 时不以顶层 `to` 复活 dot，旧配置无该字段时保留迁移）；写时删光目标 `to` 写空串。Rust `console-office::dot_wake::load_targets` 加 `has_targets_field` 判据。新增 2 条 Rust 测试 + 23 条 TS 断言。
- **M2 `write_dot_wake_config` 原子写**：`desktop/src-tauri/src/lib.rs` 改为同目录唯一临时文件 → `sync_all` → rename（Windows 上目标为已存在普通文件才先改名 `.old-<pid>` 备份，失败回滚；错误信息不含配置内容）。4 条单测（含并发读者 0 次读到半截 JSON）。
- **L1 远程成员 targets 行内校验**：`SettingsPage.tsx` 对只填一半的行（缺成员 ID / 缺收件邮箱）与归一化后重复 ID 行内红字报错并禁用保存；全空占位行可忽略。
- **L2 `console-memory /remember` 编码优化**：`handover` 域不再做语义判重向量编码与近邻扫描；更新旧条目后的向量重算改为「锁内 prepare（读文本+指纹）→ drop 锁 → 锁外 encode → 短锁 store（指纹仍一致才写）」后台补齐（`backfill.rs` 新增 `prepare_embed_static_item`/`encode_prepared_for_embed`/`store_prepared_embed`）。2 条单测。

### Codex 本机原生 turn/steer 转发器 + 桌面代理一键接入 + UC 双入口统一走插件判定（2026-12-18）

- **新增 `host/codex/app-server-proxy.mjs`**：透明 stdio 转发器，坐在桌面客户端与真 `codex.exe app-server` 之间。客户端请求/响应/通知原样透传；仅吞掉自己注入的 `turn/steer` 响应。只监听 `127.0.0.1` 临时端口，控制口每个请求须带 `x-uc-proxy-token`（启动时随机生成，写入 `stateDir/app-server-proxy.json`，退出清理）。`GET /status` 给各会话的活跃轮 `{turnId,state}`（`starting` 表示已发 `turn/start` 尚未拿到 `turn.id`）；`POST /steer {threadId,expectedTurnId,text,clientUserMessageId}` 校验后注入原生 `turn/steer`：错轮 `409 turn-mismatch`、无活跃轮/已结束 `409 no-active-turn`、状态转换中 `409 active-turn-unknown`、app-server 拒绝 `409 steer-rejected`、超时 `504 steer-timeout`。**不写队列、不跨轮、不重放**。
- **新增 `host/codex/lib/app-server-proxy-client.mjs`**：插件侧每次现读运行状态文件，`proxyStatus`/`proxySteer` 结构化返回；服务名/端口/token 不对即视为不可用。
- **`host/codex/lib/wake-endpoint.mjs`**：
  - `/console/status` 改为问转发器：可用则 `gardenSteerSupported:true`、`activeTurn` 取 **garden 绑定会话** 是否活跃（`true/false`）、`deliveryCapability:"steer-or-idle-queue"`；不可用 `gardenSteerSupported:false`、`activeTurn:null`、`queue-only`。删掉「读 `thread_turns.status` 判忙闲」的旧实现（轮进行中该表还没写，会误报空闲）。另增 `officeSteerSupported`、`appServerProxy` 诊断字段。
  - `/console/wake`（office/garden 共用）：先问忙闲。**忙** → 校验 `threadId`+`expectedTurnId` → `turn/steer`；成功 `ok:true, stage:"steered", deliveryMode:"steer", turnId, expectedTurnId`；失败/错轮/未知一律 `ok:false`，**绝不回落写队列**。**空闲** → 保留原队列唤醒（office 原话术 / garden 原正文）；回执统一带 `deliveryMode:"idle-queue-start", delivered:true`（含无法核实的 garden 直塞；office 空闲成功回执也带上）。**状态不明/无转发器** → `ok:false no-proxy/proxy-status-timeout`，不猜空闲不写队列。**并发同 eventId** → 第二个 `ok:false inflight`；已确认事件重推 → `ok:true duplicate:true` 沿原 `deliveryMode`。
  - 诊断端点 `/console/steer-direct` 默认关闭（需 `cfg.enableSteerDirect === true`）。
- **`rust/crates/console-shared/src/wake.rs`**：`deliver_wake` 不再因 `wakeQueueDb` 直写 `queued_items`，办公室/花园统一 POST 宿主插件判定；插件非 ok/不可达 ⇒ 如实 `Silent`，不回落直写。`queue_direct_to_codex` 暂留但不再被调用。
- **`rust/crates/console-office/src/wake.rs`**：日志按回执 `deliveryMode` 记 `push-plugin-steer` / `push-plugin-idle-queue` / `push-plugin-http`；去掉已不可达的 DirectQueue 日志分支。
- **`extensions/vr-garden/console-garden/src/wake_bridge.rs`**：`BusyGate` 新分派——`(支持插话, 空闲) → Free`（修复「支持插话但空闲」被误当忙、把合法 `idle-queue-start` 误判成忙转闲竞态）；`(支持插话, 忙) → SteerCapable`；`(支持插话, 未知) → Unknown`。
- **测试（均离线/隔离，不碰正式服务）**：
  - `tools/test-codex-app-server-proxy.mjs` 44/44（模拟 app-server）：透明转发、拆包/UTF-8、server→client 请求、token 401、忙闲生命周期、错轮/错 thread/空文本/缺字段、已结束 409、拒绝、超时、starting、子进程崩溃、启动失败不残留、客户端模块。
  - `tools/test-wake-purpose.mjs` 78/78（含假 app-server + 真 HTTP 插件端点）：无转发器/有转发器空闲/忙时 office+garden steer/错轮/并发 inflight/重复/结束时序/空闲后重推。
  - `tools/test-codex-steer-isolated-real.mjs` 12/12（**隔离真机** 真 `codex.exe app-server`，临时 `CODEX_HOME`、无登录、只读 config）：initialize/thread/轮内 steer 成功（turnId 同轮）/结束后 409/错轮 409/退出清理。
  - `cargo test -p console-shared -p console-office`：全过（含新回归 `codex_with_wake_queue_db_still_goes_through_plugin_and_never_double_writes`、更新后的 `office_e2e`）。
  - `console-garden` 全量通过（含新 `steer_capable_but_idle_is_free_and_accepts_idle_queue_start`、`busy_steer_capable_rejects_idle_queue_start_as_race`、`codex_with_wake_queue_db_goes_through_plugin_and_keeps_garden_brief`）。
  - **接入顺序**：先用 `Codex-UC-Install.cmd`（或 `install-host-plugin.mjs --host=codex --native-steer`）给桌面装好转发器并重启 Codex，再切到本版 UC 构建；否则新代码的 `/console/wake` 会如实回 `ok:false no-proxy`。回退用 `Codex-UC-Remove.cmd` 或桌面「Codex 无代理启动」快捷方式。
- **Windows 可执行启动器（#1537，补 #1534 缺口）**：桌面是直接 CreateProcess/spawn `CODEX_CLI_PATH` 指向的文件，不能是 `.cmd` ⇒ 新增 `host/codex/bin/uc-codex-proxy-launcher.exe`（C# 源码 `host/codex/bin/launcher-src/UcCodexProxyLauncher.cs`，系统自带 `csc.exe` 可重编，无需 SDK）。行为：跳过 `-c/--config` 等带值选项后首个位置参数是 `app-server` → 用 node 跑 `app-server-proxy.mjs --real <UC_CODEX_REAL_EXE> --state-dir <dir> -- <原始参数>`；其余子命令（`--version/--help/queue/exec…`）原样短路直连真 codex.exe。stdio 显式重定向+字节级泵送（实测 .NET `Process.Start` 未重定向时在 PowerShell 下不继承父 stdout，会无输出）。环境变量：`UC_CODEX_REAL_EXE`（必需）、`UC_CODEX_NODE`/`UC_CODEX_PROXY_NODE`/`UC_CODEX_PROXY_STATE_DIR`（可选；显式指定指错就报错，不静默回退）。stderr 诊断用纯 ASCII 英文（避免 OEM 代码页乱码）。`.gitignore` 加 `!host/codex/bin/` 例外让启动器与源码可进版本库。测试 `tools/test-codex-proxy-launcher.mjs` **31/31**（桌面同款 Node spawn 直启 `.exe`）：非 app-server 子命令短路（--version/--help/queue --help/未知子命令/-c 在前）、缺/错 `UC_CODEX_REAL_EXE` 与 `UC_CODEX_NODE` 报错、`-c 'model_verbosity="high"'` 引号保真、真 codex 经启动器→转发器→隔离 `CODEX_HOME` 完成 initialize/thread/turn/轮内原生 steer 成功（同轮 turnId）/结束后空闲、含空格与中文路径（启动器/真 codex/转发器/stateDir 全带空格中文）仍工作、拆成两半写入含中文 emoji 的 JSON-RPC 行完整往返、关 stdin 后启动器随 node 退出且真 app-server 子进程无孤儿。默认路径解析（不设 `UC_CODEX_PROXY_NODE`/`UC_CODEX_PROXY_STATE_DIR`，走仓库相对位置与 `CODEX_HOME/unified-console-state`）另用手测确认通过。
- **桌面代理安装器与一键脚本（`host/codex/desktop-proxy.ps1`、`scripts/bundle/{install-host-plugin.mjs,Codex-UC-Install.cmd,Codex-UC-Remove.cmd}`、`desktop/src-tauri/tauri.conf.json`）**：
  - `install-host-plugin.mjs --host=codex` 新增 `--native-steer`（仅 Windows 当前用户 Codex Desktop，拒绝临时 `--codex-home`）：安装/撤销时调用 `desktop-proxy.ps1 -Action Install|Remove`，把 `host/codex/bin`、`app-server-proxy.mjs` 按「launcher 源码+proxy+node 路径」哈希版本化复制到 `%LOCALAPPDATA%\UnifiedConsole\CodexProxy\<id>\`，用系统 `csc.exe /define:UC_DESKTOP` 编译启动器并写 `node.txt`；设置用户级 `CODEX_CLI_PATH` 指向该启动器（已有别的覆盖则报错保留原值，不覆盖）。失败时脚本如实非零退出，MCP 与钩子已处理结果保留。
  - `Codex-UC-Install.cmd` / `Codex-UC-Remove.cmd` 是安装包 `tools/` 下的一键入口；`tauri.conf.json` 把 `install-host-plugin.mjs/.cmd` 与两个一键脚本映射进安装包 `tools/`。安装说明见 `host/安装包接入说明.md` 与 `scripts/bundle/install-host-plugin.md`。
  - `desktop-proxy.ps1 -Action Remove` 只撤 UC 自己管的 `CODEX_CLI_PATH` 并删桌面「Codex 无代理启动.lnk」；`-Action Bypass`（快捷方式目标）仅在 Codex 完全退出后以清空环境变量方式直接拉起 `ChatGPT.exe` 一次，不改配置。安装流程自带隔离 check（临时 `CODEX_HOME` 起 `app-server`、核对子进程是安装目录的 `codex.exe`、`/status`+`initialize` 往返、退出清理）。`UC_DESKTOP` 模式启动器从同目录读 `app-server-proxy.mjs` 与 `node.txt`，自动定位 Store 包内的真 `codex.exe`（先找运行中的 `ChatGPT.exe` 所属包，再取 `%LOCALAPPDATA%\OpenAI\Codex\bin` 最新），同目录缺 proxy/node 时退回直连。
  - **MCP 入口自动回调**（`host/codex/mcp-entry.mjs`、`host/codex/lib/desktop-wake.mjs`）：启动器拉起 Rust MCP 后异步 `attachDesktopWake`——仅当 `proxyStatus` 显示转发器可用才在 `127.0.0.1:19393`（`CONSOLE_CALLBACK_PORT`，0 关闭）起一个共享回调监听并向控制面登记 `host`；多个 MCP 会话中只有持有监听者服务、退出后由其余会话 5 秒级接管；注册成功 60 秒续报。不再依赖人工起的 `wake-daemon.mjs`，也不开其空闲收尾扫描。单测 `node --test host/codex/desktop-wake.test.mjs`（注册一次、接管、退出后回调关闭）。
  - **实测（正式桌面）**：2026-12-18 02:05 重启宿主后 `CODEX_CLI_PATH` 指向 `%LOCALAPPDATA%\UnifiedConsole\CodexProxy\1E5964CF…\uc-codex-proxy-launcher.exe`，`codex.exe` 的父进程为 `app-server-proxy.mjs`；`/console/status` 返回 `gardenSteerSupported:true`、`appServerProxy:{available:true,state:"active"|"idle",activeTurnId}`、`deliveryCapability:"steer-or-idle-queue"`；UC 重编并切新构建后三入口（DSH/Antigravity/Codex）均上报忙态字段。同轮 steer 的真实对话验收仍待实测，保留此边界。

<a id="0.1.2"></a>

## 0.1.2 · 2026-12-15

在 0.1.1 基础上补了一批功能与修复：远程成员邮件唤醒从一个 Dot 扩成多目标，修了 0.1.1 里几处会被用户直接撞上的问题，并补齐了记忆库维护闭环。完整面向使用者的说明见 [docs/release-notes-0.1.2.md](docs/release-notes-0.1.2.md)。

### 远程成员邮件唤醒：多目标

- `targets` 多目标（Dot / Gemini 等），主题前缀区分、按 `(target, seq)` 去重、1 秒热读配置；桌面端标题统一为「远程成员邮件唤醒」。
- 办公室称呼字段读写成 `term`（此前总显示「用户」且存不进去）；保存设置不冲掉 `targets`。配置说明见 [docs/remote-member-wake.md](docs/remote-member-wake.md)。

### 修复与稳定性

- 记忆库维护闭环补齐：向量判重、`/write` 路径、`/edit` 语义、活动流水/有效小时/审计恢复、做梦待办收口、宿主插件字段名兼容。
- 一批内部安全加固与桌面端稳定性修补（本机接口鉴权与输入校验、保存设置保留未知字段、探活缓存与数据根判断沿用 0.1.1）。

<a id="unreleased-2026-12-15"></a>

## 开发中（main）· 2026-12-15

### 安全与稳定性：2026-12-14 代码审查 7 项修复

- **H1 `scene_connect` 先绑定再写状态**（`extensions/vr-garden/console-garden/src/http/scene.rs`）：三条分支（重连重建 / 接管沙盘 / 新开实例）都改为**先** `auth.bind_exclusive`，绑定成功后才改 `snapshot.player`、`authority`、写库或 `scenes.insert`。被另一台设备占位时返回 403，不再篡改真实玩家坐标、切走空间权威或留下孤儿实例；新开实例写快照失败会 `unbind` 回滚刚绑定的令牌。
- **H2 `bind_exclusive` 原子化**（`src/auth.rs`）：占位判断、换发令牌、写入 `sessions` 合并进同一把锁，消除两台 IP 并发握手都拿到合法 `vrToken` 的竞态。
- **L2 `vrToken` 密码学随机**（`src/auth.rs`）：`new_token` 改为 `getrandom` 128-bit（`vr-` + 32 位十六进制），`Cargo.toml` 新增 `getrandom = "0.2"`；随机源失败时退回旧格式并记 `tracing::error!`。
- **M1 扩展控制接口要求内部凭条**（`rust/crates/console-supervisor/src/server.rs`）：`POST /extensions/:id/{start,stop,restart}` 与 `/media/service` 共用 `require_internal_token`（`x-console-internal`，缺/错 403）。桌面端 `desktop/src/api/garden.ts` 的 `controlGardenExtension` 与 `desktop/src/api/client.ts` 的 `restartService('vr-garden')` 都改为带凭条。
- **M2 `entry` 路径禁止逃逸**（`rust/crates/console-supervisor/src/extensions.rs`）：`resolve_entry_exe` 拒绝绝对路径、`..`、盘符前缀；命中候选后再用 `normalize_abs_path` 校验落在扩展目录内。合法子目录相对路径仍可用。
- **M3 资源接口不在全局锁里做同步磁盘 IO**（`src/http/assets.rs`、`src/store.rs`）：新增 `get_asset_meta` / `record_asset`；`GET/PUT /v1/assets/:id` 改为短持 `store` 锁后异步 `tokio::fs` 读写（PUT 先写 `.part` 再 rename，登记失败清文件）。
- **L1 轮询防重入**（`desktop/src/pages/VrGardenPage.tsx`）：`refreshLive` 加 `liveInflightRef` 计数守卫，非 `force` 在途时跳过；`force` 仍放行。
- 回归测试：`console-garden` 的 `tests/lan_auth.rs` 新增 3 条（被拒不改玩家坐标/权威、被拒不留孤儿实例、并发 `bind_exclusive` 只成功一台）；`console-supervisor` 新增 `extension_control_endpoints_require_internal_token`、`resolve_entry_exe_rejects_escape_attempts`。旧实现下这些测试会红。

### 办公室邮件唤醒：支持多目标（Dot / Gemini 共用发件 Gmail，主题分类隔离）

- **配置**（`rust/crates/console-office/src/dot_wake.rs`、`dot_wake/gmail.rs`、`wake.rs`）：`office/dot-wake-config.json` 新增可选 `targets` 数组：
  ```json
  {
    "enabled": true,
    "oauth": { "clientId": "...", "clientSecret": "...", "refreshToken": "..." },
    "from": "sender@example.test",
    "targets": [
      { "id": "dot",    "to": "inbox@example.test", "subjectPrefix": "[Dot Office Wake]" },
      { "id": "gemini", "to": "inbox@example.test", "subjectPrefix": "[Gemini Office Wake]" }
    ]
  }
  ```
  不写 `targets` 时与旧版等价（单目标 `dot`，`to` 取顶层 `to`，前缀 `[Dot Office Wake]`）。发件 OAuth 凭据/`from`/`proxy` 顶层共用，可被单个目标覆盖 `from`。
- **分类与去重**：`classify_dot_wake_for(msg, target_id)` 按目标匹配 `to` 含 `target.id` 或 `"@all"`，`source == target.id` 防回声，确认类 / `bili` / `memory` / `maint` 照旧排除。队列 `office/dot-wake-queue.json` 条目新增 `target` 字段，按 **`(target, seq)`** 去重；旧条目无 `target` 视为 `dot`。`wake.rs` 的 `deliver_to_target` 不再只对 `dot` 入队，统一交给 `dot_wake.enqueue` 按配置分类。
- **发信格式（纯序号、不含聊天正文）**：
  - `gemini`：Subject `[Gemini Office Wake] #<seq>`；Body `Office wake signal #<seq>. Read details from unified console office.`
  - `dot`：Subject `[Dot Office Wake] #<seq>`；Body `Dot office wake signal #<seq>. Read details from unified console office.`（历史措辞保留）
  - 正文均是单行 `text/plain; charset=utf-8`，只有序号；收件侧按主题前缀区分类别即可互不串台。
- **状态回显**：`/api/state` 的 `dotWake` 原有 `enabled/configured/pendingCount/sentCount/lastError` 不变，新增 `targets: [{ id, configured, subjectPrefix }]`。
- **桌面端保存设置不冲掉 `targets`**（`desktop/src-tauri/src/lib.rs` `write_dot_wake_config`）：设置页只提交旧 6 字段，写入前读取现有文件、保留 payload 里没有的字段（`targets` 等）。
- 实测：`fish → gemini`（seq 1419）只入队 `gemini` 一条并 `sent`；`fish → dot`（seq 1420）只入队 `dot` 一条并 `sent`。
- 相关文档：[docs/remote-member-wake.md](docs/remote-member-wake.md)（远程成员邮件唤醒配置、多目标示例与主题分类）、[05-宿主插件与远程接入](docs/设计文档/05-宿主插件与远程接入.md)。

### 桌面端：办公室称呼字段修正

- **`fetchOfficeAddress` / `saveOfficeAddress` 读写字段对齐后端**（`desktop/src/api/client.ts`）：办公室 `address` 工具的请求与返回都用 `term`，原前端读 `address`、传 `{ address }` —— 结果设置页「办公室称呼」永远读不到 `address.json`（一直显示默认「用户」），修改也存不进去。现改为读 `data.term`、传 `{ term }`。

<a id="unreleased-2026-12-14"></a>

## 开发中（main）· 2026-12-13 ~ 2026-12-14

### 记忆库：补齐迁移漏项与维护闭环

- **`/remember` 向量判重恢复**：同域近邻余弦 ≥ 0.86 时不再新建，改为把正文追加并回已有条目（`version+1`、写审计与活动流水，回执 `mode:"merged"`）；≥ 0.72 提示近邻；`dryRun` 只预览、`force` 跳过判重。交接域一律不合并；类目跟随同域近邻（交接要求同工作区），否则落本域兜底。`/save` 带 `rel` 已存在则更新（`expectedVersion` 对不上 409）。
- **`POST /write` 按目录树路径填表补回**：`static/memory`、`static/handover`（落 `handover.db`）、`dynamic/persona`（新建后 `pinned=1, inject_kind='always'`）、`dynamic/compete`、`dynamic/builtin/agent|user`（永久档 memos，topic 白名单）。此前 `/write` 被错误指向 `/remember`，不认 `path`。
- **`/edit` 语义补齐**：`replace` 改为全局替换，`append` 规范化空行；支持 `aliases/origin/domain/verified/track/scope/pinned/section/injectKind`；`status` 值域校验；无任何改动回 400；回执 `changed` 改为改动数组。
- **活动流水与「有效小时」恢复**：`/recall`、`/find`、`/get`（无 `noheat`）、`/remember`、`/edit`、`/pool`、`/export`、`/remove`、消化等入口重新往 `events` 写活动流水（此前只剩 `/multi` 等在写，`events` 停在 12-06）。`active_hour_marks()` 重新增长，沉降衰减与消化触发恢复正常。
- **变更审计 `audit` 恢复**：新建/编辑/状态变更/消化/合并/做梦复核重新写 `audit`（正文只存 sha256 前 16 位与长度）；此前只有 `/remove` 在写。
- **做梦待办 `dream_pending` 收口**：`rewrite`/`merge`/`archive` 记入后，版本未变的待办不再被抽进做梦候选；`/edit` 改完立即清失效待办，调度 tick 与下次 `apply` 也清并返回 `deferredCleared`。
- **维护任务书文案**：`prompts/maint-dream.md` 及维护文档补「待办清单怎么产生、怎么收口」；修复任务书 `{{taskId}}` 为空（宿主插件读错字段名，`taskId` / `notifyToken` 改为 camelCase 兼容）。
- 相关文档：[记忆维护机制](docs/记忆维护机制.md)、[04-后端与数据设计 5.8](docs/设计文档/04-后端与数据设计.md)。

### 可选扩展（DLC）托管与 VR 花园（《共在之境》）

- **控制面扩展托管（`console-supervisor`）**：新增 `extensions.rs` 与 `/extensions`、`/extensions/:id/{start,stop,restart}` 路由，按 1 秒 TTL 扫描 `<UC 根目录>/extensions/*/extension.json` 并在 `/status` 的 `extensions.items` 回显；坚持「扫描绝不启进程、默认忽略 `autostart`、清单只读不写」。拉起前按 `data/switches.json` 的 `lanEnabled` 注入 `GARDEN_LISTEN_HOST`（`0.0.0.0` 或 `127.0.0.1`），默认端口 `19390` 被占时先按 PID 与 exe 绝对路径精准清理孤儿进程，仍被占则自动递推至 `19410..=19430`；停止时按进程树终止（`taskkill /F /T`）并等待端口释放；`GET /extensions` 同步提供局域网候选地址 `lanAddress` 与 Windows 防火墙专用网络入站只读检测 `firewall`（仅生成放行命令，绝不自动提权执行）。
- **MCP 花园工具按需加载（`console-mcp`）**：仅当检测到已安装 `extensions/vr-garden/extension.json` 时在 `tools/list` 暴露 `garden_read` 与 `garden_write`；处于花园专用工作区（`extensions/vr-garden/workspace`）时额外加载 `garden_pool_write`（自动注入 `sourceSpace: "vr-garden"`）并屏蔽普通 `pool_write`；未装扩展时零痕迹、调用返回 `-32602`。`garden_read(view="board"|"map"|"view")` 自动提取标准 MCP `image` 内容块；`console_switch_session` 补齐可选 `purpose` 参数（花园会话传 `"garden"`）。
- **VR 花园后端（`extensions/vr-garden/console-garden`，独立 Cargo 包）**：
  - 实现 8 个 camelCase 持久化开关（`vrMode` / `speechInput` / `speechOutput` / `motion` / `hearingRouting` / `randomWake` / `lanEnabled` / `concurrencyMode`，默认仅 `concurrencyMode=true`），其中 `vrMode` 联动 3 个重型模型与强制锁定 `hearingRouting=true`，且绝不改动 `concurrencyMode`。
  - 实现局域网三层鉴权（回环全放行、局域网未握手仅放行 `/healthz` 与 `/v1/scene/connect`、单设备独占绑定 `IP + vrToken + sceneRunId`，`/v1/debug/*` 与 `/v1/sandbox/state` 强制仅回环）。
  - 实现 2D 沙盘与 VR 空间位置单一权威（`sandbox` / `vr`）及无缝接管、`/v1/scene/disconnect` 切回沙盘、三态呼叫进房（`absent` / `calling` 30 秒惰性超时 / `present`）、听觉距离路由（5m 原话 / 5–15m 旁听提醒 / 15m 外静默，2D 默认关闭全场可闻）与 3/8/10 句 AI 闲聊刹车、共享 SVG/位图画板、完整斗地主三人裁判与手牌隔离（坐满 3 把牌桌椅自动开局并唤醒首家 AI）、音色双目录（`voices/builtin` 与 `voices/custom`）与缺失回退明示。
  - 从 Unity 场景提取 1:1 真实地形、48 点可行走边界、16 个旋转建筑多边形与 30 个座位落盘至 `extensions/vr-garden/scene-map.json`，供 `POST /v1/read(map)` 与 `GET /v1/sandbox/state` 同源消费；并打通 2D 沙盘下 AI 响应呼叫自动落位、文字发言直通上帝视角与同场路由、离场/请出自动释放占座。
- **桌面端 VR 花园页面与动态扩展代理（`desktop/`）**：
  - Tauri 壳层新增 `extension_request` 命令（共 34 个命令），按需向控制面查询并缓存扩展动态端口（4 秒 TTL）。
  - 仅在检测到 `vr-garden` 扩展时于左侧导航、左下服务健康胶囊与浮卡（含启动/重启/停止）、以及日志页过滤器中动态显示「VR 花园」。
  - 新增 `VrGardenPage` 及 `components/garden/*`：1:1 真实旋转多边形 2D 沙盘画布（点击寻路、`WASD`、`E` 入座起身、拖拽 AI、听觉环、浮动气泡）、可独立折叠的左侧聊天/事件双模式栏（收起呈实心圆角绿块事件堆叠）、右上成员（复用 `SidebarMemberList` + 手风琴详情与音色子菜单）/常规与网络卡、右下独立 VR 模式卡、底部上下文斗地主扑克牌桌，以及工作区、画板（兼容 SVG 与位图预览）、防火墙命令弹窗；全面接入 UC 原生弹簧进退场动效，停服时沙盘平滑淡出卸载并禁止交互，服务重启自动重置事件游标防止断流。

<a id="0.1.1"></a>

## 0.1.1 · 2026-12-12

修 0.1.0 里几个会影响实际使用的问题。**记忆库的自动维护（做梦 / 提炼）在 0.1.0 里完全没跑**，这版把它接通了。

### 记忆库自动维护恢复

- **自动调度补回来了**：每小时检查一次「该不该跑」，条件满足就自动建维护任务。判据沿用原来那套——攒够 20 条新条目，或距上次超过 7 天。0.1.0 的后端只有判断接口，没有建任务的那一环，所以任务一直是停的（实测最后一次是 12-03，之后 9 天零任务）。
- **维护会话自动创建**：任务建好后由宿主插件自动领走，在维护工作区新建一个会话把活干完，全程不需要人介入。
- **顺带修掉三处会让它卡住的缺陷**：插件依赖声明漏了 `sessionController`（拿不到就没法建维护会话）；轮询一旦卡在一轮不返回就再也不发起新的；领取接口的返回字段名对不上，导致「后端已经把任务租出去了、插件却以为没领到」，任务永远停在可领取状态。

### 其它

- **发版接口收紧**：发布 GitHub Release 现在要求本机内部凭条，凭条缺失时直接拒绝。这是对外不可逆动作，不能沿用「单机跑没凭条就放行」的策略。
- **桌面端探活加缓存**：此前每个前端请求都会先探一次控制面，Git 画布和办公室同时刷新时本机请求量翻倍。现在 2 秒内复用上一次结果。
- **数据根判断修正**：首次启动时目录还没建出来的情况下，同一个数据目录可能被误判成两个（Windows 大小写与斜杠差异），报「后台不属于当前数据目录」。现在回退分支做路径规范化比较。

<a id="0.1.0"></a>

## 0.1.0 · 2026-12-12

首个 Windows 安装包。此前只提供过免安装的便携目录，这是第一次出 NSIS 安装器。

### 安装与数据

- **有安装包了**：`UC_0.1.0_x64-setup.exe`，按用户安装（不需要管理员），装到 `%LOCALAPPDATA%\UC`，开始菜单有快捷方式。
- **数据跟着安装目录走**：记忆、办公室、Git 记录、模型、界面缓存全部在 `<安装目录>\local\` 下（`data` / `models` / `webview`）。此前安装形态会回落到 `%LOCALAPPDATA%\UnifiedConsole`，装到 D 盘、数据却留在 C 盘。现在备份、搬迁、卸载都只处理一个目录。
- **卸载保留数据**：卸载程序不删 `local\`（那是你的数据）。要彻底清干净手动删。
- **后端随包**：七个服务程序、内置 Git（MinGit 2.56.1）、GitHub CLI 都在安装目录里，干净机器不需要另装。

### 宿主插件

- **插件源码随包**：`host\` 下有三套（DSH / Codex / Antigravity），`shared\` 是共用模块。
- **不自动接入**：UC 不会把它们装进任何宿主，也不会改动宿主的配置。要用哪套、怎么接，看 `host\安装包接入说明.md`。
- **不能拷走用**：插件用相对路径引用同级的 `shared/`，三套深度还不同（`../../` 与 `../../../`），单独拷出去会报找不到模块。只能原地接进去或建软链指回来。

### 界面与默认值

- **默认称呼改为「用户」**：此前写死成「老大」，安装包发给别人会显示作者的叫法。设置页可改。
- **界面存储隔离**：安装版的 WebView2 数据放在安装目录的 `local\webview\`，不再和同机其它 UC 共用一份。此前共用会导致「快速开始」向导被误判成已看过而不再弹出。

### 分发内容

- **不含模型与词表**：向量模型（bge-small-zh-v1.5）、ONNX 运行时、情绪词表都不随包分发，由用户在「快速开始」第一步自行下载。包内 `local\models` 是空目录。
- **许可**：本体 GPL-3.0-only，安装器带完整条款；第三方许可在 `NOTICE.md` 与 `third-party-licenses\`。

### 已知限制

- 首次启动需要下载约 41 MB 的模型文件才能启用语义检索；不配也能用，退回关键词检索。
- 桌面需要 WebView2 Runtime（Win10/11 一般自带）。
- 干净 Windows 机器未做完整验收。
- 宿主插件要手动接入，暂无自动化安装工具。

<a id="未发布"></a>

## 已合入 main，尚未发版

### 复审修复（2026-12-11）

- **Git 写接口加本机凭条**：`console-git` 的写请求（登记仓库、clone、init、commit、discard、rollback、push、GitHub 账号操作等）统一要求 `x-console-internal` 凭条，缺失或对不上返回 `401 need-internal`。此前只有发布接口校验，同机其他账号的进程可以先 `/api/repos/add` 登记任意目录，再 `/api/discard`、`/api/rollback` 改坏工作区。桌面端与 MCP 自动带凭条，读接口不受影响；没有凭条文件的单机独立运行保持放行。
- **克隆只收远端地址**：`file://`、UNC（`\\主机\共享`）、本地盘符路径一律拒绝并说明原因（本地目录改用「添加已有仓库」）。UNC 会让 Windows 先把 SMB/NTLM 认证发给对方主机。
- **慢操作不再拖住探活**：clone / fetch / pull / push / merge / discard / rollback 等改为在后台线程池执行，长任务期间 `/health` 不会被挤超时、被控制面误判 `stale` 重启。
- **媒体扫码不再永久锁死**：B 站与抖音去掉界面上已经没有的独立 `login` 开关闸门，历史配置里关过它的人也能重新扫码；仍受「功能总开关 + 服务就绪」控制，字段保留兼容旧配置。
- **Qoder 宿主先启动也能唤醒**：内部凭条改为按需读取（控制面后启动或凭条刷新后自动恢复，不必重启宿主），凭条比较改为定长比较；开号名片失败会跟着心跳重试。
- **桌面端启动与关窗更稳**：并发触发「确保服务在跑」不再起两个控制面（串行锁），等待探活改用异步睡眠；关窗口时只给音频采集线程置退出标志，不再同步等待（声卡驱动卡住时窗口照样能关）。
- **GitHub 登录引导轮询收敛**：轮询只跟随登录状态变化，不再因为每次拿到新状态对象就重建定时器。

### GitHub 账号入口与 Git 界面

- **GitHub 账号移到左下角**：未登录时点「登录 GitHub」打开设备码引导；已登录时显示账号和头像，点开可访问 GitHub 主页或退出。本地仓库不需要登录。修复原账号弹窗反复打开时可能触发的渲染错误。
- **GitHub 账号状态修复**：Git 服务就绪后立即重新读取登录状态；按 Esc 关闭登录弹窗时保留退场动画，退出时账号浮卡不再先清空头像和名字。旧版 gh 不识别用户参数时，自动换成兼容方式重试一次。
- **办公室头像**：自己的消息优先显示 GitHub 头像，图片加载失败时回退本地头像；退出后恢复用本地头像，可重新从聊天里更换。办公室称呼不随 GitHub 账号名变化。
- **Git 面板更紧凑**：未提交改动和提交对比的红绿差异在文件卡片内展开，简化同步、冲突和 GitHub 提示。丢弃改动和推送仍需确认，创建本地提交不会自动推送。

### 通用宿主接入、桌面引导与记忆向量增强

- **桌面端引导与托盘打磨**：新增首次启动双线拉开三步「快速开始」引导（`UC` 居中后两线反抽对齐卡片中心并沿外侧拉开，提供向量模型、宿主 MCP 与可选抖音 CLI 的检测、Agent 提示词复制与刷新检测；仅首次自动展开，之后可在设置页重开。引导里原来的 `emotion-word-vad.json` 检测条目已随情绪 v3 移除 —— v3 默认用结构化事实状态机不读词表，只有显式 `CONSOLE_EMOTION_ENGINE=legacy` 回退旧引擎时才可选读取该文件）。修复快速开始弹窗从关闭切到打开时的渲染错误。修复托盘双主题图标与自绘透明托盘菜单（补齐 `tray-menu` 权限、右键仅响应 `Up`、`win_show`/`win_minimize_main` 明确操作主窗口、失焦防抖隐藏），新增 `npm run build:tauri` 自动同步根目录 `UC.exe`。
- **通用宿主 L1–L3 接入与生命周期租约**：`console-shared` 与桌面端支持 `UC_BIN_DIR`/`CONSOLE_BIN_DIR` → 同级目录 → 源码仓库自动发现，数据与模型支持 `.uc-portable` 便携目录及 Windows `%LOCALAPPDATA%\UnifiedConsole`。`console-mcp.exe` 新增零 Node 依赖 detached 拉起 `console-supervisor.exe` 并每 15 秒续租 `kind=host`（退出释放）；`console-supervisor` 新增 `/leases`、`/lease/acquire`、`/lease/heartbeat`、`/lease/release` 及无活跃租约满 45 秒宽限自动停服；`UC.exe` 持续续租 `kind=desktop`（托盘退出释放）。放开任意合法 `agentId` + `hostName` 登记；`console-office` 唤醒优先 `/console/wake` 并兼容回退 `/dsh-office/wake`。
- **稳定与性能修复**：`console-supervisor` 子进程启用 `CREATE_NO_WINDOW` 启动，消除 Windows 命令行黑框；`console-mcp`、`console-office` 与 `console-supervisor` 本地 HTTP 客户端显式启用 `.no_proxy()`，避免系统代理拦截 `127.0.0.1` 导致 `502`。
- **办公室会话绑定与归档过滤修复**：修复 DSH 宿主插件（`host/plugin/lib/workspaces.mjs`）未读取 `~/.dsh/storages/workspace.json` 的 `global.archivedSessionIds` 导致已归档会话仍出现在绑定列表的问题；修复 `console-supervisor` `DELETE /bindings` 仅接受 JSON 请求体导致前端 Query 解绑报 `415` 的问题；修复 `/agents/:id/workspaces` 命中空缓存时阻断回退到 `sessions-fallback` 的问题。
- **记忆库 ONNX 向量增强**：`console-memory` 扩展从 `models_root` 与程序同级目录查找 `onnxruntime.dll`，并补齐静态层全写入/改写入口（`/remember`、`/write`、`/save`、`/edit`、`/buffer/digested`、`/consolidate`、`/tasks/:id/apply`）的即时补向量逻辑（严格跳过 `origin='pool'` 竞争档、`inject_kind='always'` 永久层、交接与非活跃条目）。
- **接入规范更新**：重写 [4.0 插件标准包](docs/4.0插件标准包/README.md) 与 [通用接入模板](docs/4.0接入候选/README.md) 为 L1（零代码纯 MCP）/ L2（会话与工作区）/ L3（唤醒与记忆钩子）三档通用接入说明。
- **成员侧栏**：办公室与记忆库的永久层共用成员列表，统一头像、在线状态、选中与悬浮样式。
- **记忆署名**：新写入的静态记忆、竞争档与交接优先使用成员卡的当前昵称；未配置时回退到宿主名。DSH 不再统一使用固定的默认昵称。打开竞争档、交接页或返回窗口时会重新读取当前署名，不再沿用启动时的列表。
- **心境注入去重**：DSH、Codex 和 Antigravity 不再因「几分钟前」变化重新注入心境；Codex 和 Antigravity 也会跳过重复心境，有变化或恢复平静时只更新一次。桌面仍显示时间。
- **情绪系统 v3**：情绪引擎重写为结构化事实状态机，拆成输入、判定、状态、输出四层；按 `(session_id, check_key)` 维护跨轮阻塞，同一稳定键反复失败才累计挫败，修通才如释重负，不再按工具调用次数推断「疲惫」。状态按成员隔离在 `<memory_dir>/emotion/<agentId>.db` 的 `emo3_*` 表，默认不读情绪词表、保持单行自然中文输出、平静时不注入。同一回合轮次边界改挂宿主真结束事件，修掉此前情绪数据整体错一格的问题。引擎由 `CONSOLE_EMOTION_ENGINE` 单开关控制（`v3` 默认／`legacy` 秒级回退／`off` 总闸），旧 `emo2_*` 表不改不删。迁移与回退步骤见 [情绪 v3 迁移说明](docs/emotion-v3-migration.md)。
- **桌面端向量图谱**：使用静态层真实向量，优先 UMAP 投影，PCA 兜底，按余弦相似度连边。默认包含有向量的遗忘区节点，以单独配色显示；向量接口不可用时回退到类目布局。修复首屏画布尺寸、缩放与命中位置不一致的问题，打开或重置时自动适配画面，静止后停止重绘。
- **工作区背景**：鼠标悬停不动时保留圆点的流光，只局部重绘；移出窗口后淡出并停帧。调整窗口尺寸或切换主题时重画背景。
- **图谱交互**：中键按住平移画布，即使鼠标在节点上也可拖动；左键点击选中，拖动和松手回弹时，节点经过哪里就挤开哪里的近邻，离开后近邻自行回位；直连节点仍会轻微牵动。快拖松手会带一点惯性，双击打开记忆，滚轮以鼠标当前位置为中心缩放。
- **桌面端 3D 向量图谱**：同一向量图谱页新增显式 `2D / 3D` 切换，保留既有 2D 行为并共用节点集、遗忘区筛选、搜索、详情抽屉与选中节点 ID，各模式独立记忆视角。后端 `GET /vector-graph?dim=3` 基于同一批原始向量独立、确定性计算 3D UMAP/PCA 坐标（不复用 2D 坐标拼随机 z、不返回原始向量、不改既有余弦相似度与过滤规则），并按投影维度与数据库指纹隔离缓存。前端按需懒加载 Three.js/WebGL 批量点云渲染，适配 UC 深浅双主题、闲置完全停帧；默认仅悬浮或选中时点亮近邻连线，支持悬浮标题、单击锁定并打开详情、双击飞向节点并设为旋转中心、搜索定位，以及左键拖空白旋转、中键任意位置平移、滚轮光标锚点缩放、节点沿屏幕平面拖拽（含快速扫过与回弹路径局部避让、阻尼回位），并妥善处理空图、窗口 resize 与 WebGL 不可用时一键切回 2D。
- **桌面端界面打磨**：补齐 5 个「引用了但从未定义」的样式（`modal-spring`、`spin-icon`、`bubble-card`、`glass-card-hover` 与 `--text-tertiary`）——此前弹窗没有入场动画、加载圈不转、卡片没有悬停反馈、永久层来源行文字色失效；删除 `global.css` 里重复定义的 `@keyframes ucSpin`。消除内容硬切：办公室右侧浮岛四个模式、记忆库竞争档与交接视图、设置页 OAuth 折叠区都改为轻量入场或弹簧过渡；日志流不再给每行都播入场动画（高频追加时整列表重播）。全局补 `:focus-visible` 可见态（此前 `outline: none` 之后没有替代品，按钮与输入框聚焦时毫无反馈），媒体账号弹窗与日志终端标题栏补 Esc 关闭、`role="dialog"`、`aria-expanded` 与焦点还原，过小的命中区用伪元素扩到 40px。三个页面 15 处硬编码半透明白改为语义 token（浅色主题下原本白底叠白不可见），18 个图标统一为 14/1.8，等宽数字加 `tabular-nums` 不再左右抖动。办公室对话区按定稿改为固定 760px。
- **3D 图谱背景与 B 站扫码**：3D 画布改为透明底并预乘 alpha，不再盖掉工作区的圆点网格与鼠标四色流光（此前切到 3D 背景整个消失）。B 站扫码登录弹窗此前只显示占位图标、扫不了码——后端 `/api/login/qr` 现在把上游返回的二维码内容编成 SVG 并以 `qrDataUrl` 返回（与抖音那条路一致），只开 `svg` 特性、不引入 `image` 库。
- **图谱页布局**：运行里程浮岛从左下移到左上，与顶部切换岛同一水平线；底部控制岛按整个窗口居中。

### 桌面端交互与数据一致性修复

- **记忆库交接摘要不显示**：交接条目原本有摘要但列表不返回，页面上每条的摘要块永远是空的；现在正常显示。
- **记忆库数据显示不实**：竞争档热度原先一律显示 50%、时间一律显示「最近」、附件永远为空、图谱弹窗热度写死 50% —— 这些都是前端读了后端不存在的字段，现已改为读取真实字段。仪表盘不再停在启动那一刻的快照，改为跟随刷新更新。
- **显示不全**：竞争档原先只显示前 200 条（库里有 447 条，247 条看不到）、缓冲只取前 16 组；现已放开为后端有多少显示多少。
- **沉降红线可调**：设置里调整红线阈值原先对列表完全无效（后端写死 30%），红线以下一条都列不出来；现在按实时热度计算并跟随设置的阈值。
- **永久层条目串台**：共有桶与成员桶的条目编号各自从头算，同号时会把 A 桶的正文显示到 B 桶条目上；现在按「桶 + 编号」区分。
- **「触发消化 / 做梦」必定失败**：点击后原本提交空候选被后端拒绝；现在自动选取待处理的条目提交。
- **运行里程可收起**：浮岛收起后不再每次打开页面都弹出来挡图谱，收起状态会记住；按钮补齐展开状态提示与更大的点击区域。
- **改派不再盲转**：点「改派」原本直接把任务转给成员列表里的下一个人，没有任何选择余地；现在先弹成员选择器，「收口」也加了二次确认。
- **读历史不再被拽回底部**：上翻查看旧消息时，任何一条新消息都会把视图强制拉回底部；现在停在原位并在输入框上方显示「N 条新消息」，点一下才跳到底。「显示更多」加载更早消息后，正在读的那条不再被顶出屏幕。
- **自己发的消息一定看得到**：上翻读历史时发消息，视图会跟着落到底部，不会把自己刚发的那条当成未读而停在上面。
- **切回办公室自动落到最新**：切到别的页面再切回来，聊天流不再停在最上面需要手动往下划。
- **启动加载更平滑**：打开软件时聊天流不再「硬切」进来 —— 消息还在加载时会等数据到了再淡入。成员头像也不再先显示默认头像再硬切成自定义头像，改为默认头像打底、自定义头像淡入盖上去。
- **发送失败不丢字**：消息发送失败时，原本已清空的输入内容和图片会直接消失；现在自动放回输入框可改后重发，发送中按钮显示进度并防止重复发送。
- **复制不再谎报成功**：复制按钮在剪贴板不可用时原本仍提示「已复制」；现在失败会如实告知。
- **弹窗可用键盘操作**：记忆库与办公室的弹窗补齐 Esc 关闭（原先绑定弹窗按 Esc 没有任何反应）、对话框语义与焦点归位；两个弹窗叠开时按 Esc 只关最上面那个。关闭绑定弹窗后不再残留上一次的搜索词和列表。
- **键盘可达**：竞争档与交接的条目卡片原本只能用鼠标点开，现在可用键盘；气泡上的引用与复制按钮原先在键盘聚焦时看不见，现在聚焦即显示。
- **数值输入**：提炼整理条数输入框原先一清空就自动跳回 100，无法删掉重打；现在可自由编辑，越界或留空时禁用保存并提示范围。
- **恢复历史版本**：恢复失败后原先确认弹窗留在原地，反复点击会不断向记忆库发起写入并堆出多余的归档版本；现在失败即关闭并说明当前正文未被改动。

### 设置与媒体页的数据真实性修复

- **设置保存不再谎报成功**：原先点保存后一律提示「设置已保存」，实际写盘结果全部被忽略；现在逐项核对，失败会列出没存上的项目并保留你的修改。
- **切主题不再丢改动**：原先在设置页改了端口、邮箱等还没保存时切一下主题，这些修改会被静默还原；现在未保存的修改不会丢。
- **媒体开关连点不再互相覆盖**：B 站与抖音的开关是整包提交的，原先快速连点两个开关时第一个改动会被第二个覆盖回旧值；现在按顺序提交。
- **媒体开关保存失败会回滚**：原先失败只提示「未落盘」，界面仍停在已打开的状态，可能长期与后端不一致；现在失败即恢复原值。
- **去掉三个假装生效的按钮**：B 站「退出 / 登录」原先只翻转界面状态、不调用任何后端却提示「已退出 B 站账号」；抖音「隔离启用」同样只改本地状态却提示「已启用」；「刷新状态」原先不请求后端、直接提示「登录态正常」。现在登录走扫码，刷新会真实查询后端，后端没有的能力不再假装有。

### 日志页与右键菜单修复

- **清屏后日志错乱**：清屏后新日志的编号从头重算，可能与后端日志撞号，导致行展开和去重错乱；现在编号独立递增。

### 桌面端全页打磨、安全加固与 Git 板块前后端对齐（待本地编译验收）

- **桌面端交互、动效与无障碍打磨**：覆盖 20 余个前端组件与页面，补齐弹窗与下拉菜单弹簧/淡入过渡（`.backdrop-in` / `.modal-pop` / `.uc-menu-pop` / `.enter-swap`）、`TrayMenuSurface` 与 `ContextMenu` 的键盘方向键及 `Home`/`End` 导航、各页搜索框一键清除与 `Esc` 层级关闭、浅色主题剩余硬编码透明白改语义 token、Git 画布拖拽光标与节点微交互、异步竞态序号保护（`loadSeqRef` / `detailSeqRef` / `diffSeqRef` / `previewSeqRef` / `searchSeqRef`），以及 `PageErrorBoundary`「重试渲染」恢复按钮。
- **Tauri 壳层与 Windows 子进程加固**：`open_models_dir` / `open_external_path` / `open_external_url` 从 `cmd /C start ""` 改为直接调用 `explorer.exe`，并拦截 URL 中的空白与控制字符，消除 `&` 截断与命令注入风险；主窗口关闭且未开启「最小化到托盘」时联动关闭隐藏的 `tray-menu` 窗口，防止退出后残留僵尸进程；`console-git`（`git` / `gh`）与 `console-memory`（`cloudsync`）在 Windows 下统一追加 `CREATE_NO_WINDOW`，消除子进程闪黑框。
- **Git 后端参数与路径边界加固**：`console-git` 的 `clone_repo` 与 `fetch` 拦截 `-` 开头参数及控制字符并补齐 `--` 参数分隔符；`POST /api/repos/clone` 增加 `path_within` 校验，禁止克隆目标落入 `data_root` 或 `git_dir` 内部。
- **Git 板块前后端契约对齐**：`console-supervisor` 的 `GET /overview` 补齐 `git` 服务并发探活与 `backends.git`；前端 `fetchControlLogs` 新增 `'git'` 服务归类（不再误归入 `control`），日志页支持按 `git` 过滤；`vite.config.ts` 补齐 `/proxy/git` 开发代理；`client.ts` 的 `GitErrorCode` 补齐 `not-found` / `not-a-repo` / `forbidden-path` / `git-unavailable`。

### Git 画布视觉系统、写操作补齐、红绿 Diff 与记忆页修复

- **Git 画布正交视觉系统、连线统一与自适应图例侧栏**：新增 `desktop/src/components/gitVisualSystem.ts` 及深浅双主题语义 token，区分已同步、仅本地、远端独有、冲突、未提交虚化与已搁置灰化 6 类节点及分支状态标签；统一实线（已提交）与虚线（未提交/预览/虚拟分支）几何轨迹，新增分支的首个未提交节点与虚拟分支节点均对齐分叉点正下方，消除首提交跳位；新增可折叠自适应图例侧栏（状态持久化至 `localStorage['uc-git-legend-open']`，按容器高度 `calc(100% - 108px)` 自适应，吸顶标题配合主题色 6px 滚动条，滚轮独立滚动不截断、不误触画布缩放）。
- **多仓库总览**：仓库块左对齐、默认从上往下排，新建或添加的仓库接在末尾；仓内提交仍从左往右，仍可手动拖动整个仓库。画布最小缩放从 35% 降到 10%，最大仍为 220%。
- **全量提交图与 4 个本地写接口**：`console-git` 的 `GET /api/graph` 与前端 `fetchGitGraph` 默认 `limit=0` 返回完整提交历史（移除 200 条截断，前端超时放宽至 60 秒）；`GET /api/status` 新增 `stashes` 与 `stashCount`；后端新增 `POST /api/discard`（按文件丢弃改动，支持已修改、仅暂存新文件与未跟踪文件三类路径并在冲突态拦截）、`POST /api/stash/push`、`POST /api/stash/pop`（临时搁置与原位灰化节点恢复，前端加 `stashBusyRef` 互斥防连点 `.git/index.lock` 竞态）与 `POST /api/rollback`（显式区分保留历史的「生成新提交 `revert`」与重写分支指针的「恢复当时提交 `reset`」，弹窗补齐异常 `finally` 状态恢复）；并在 `console-git/src/ops.rs` 补充 3 个真实临时仓库集成单测。
- **[GitHub Desktop](https://github.com/desktop/desktop) 风格红绿 Diff、子菜单视觉打磨与全站微动效**：新增 `desktop/src/components/GitDiffViewer.tsx`（旧/新双列行号、增删块着色、词级/字符级行内红绿高亮与 `GitDiffStatBadge` 变更条，多文件文件头采用 4 格 `table-row` 对齐），接入提交详情抽屉、未提交改动抽屉与提交对比弹窗；统一 Git 画布右键菜单、弹窗头部/卡片、远端搜索/仓库详情/设备码登录视觉体系（`.git-menu` / `.git-modal-header` / `.git-panel-card` / `.git-remote-card` / `.git-kv-list` / `.git-device-code`）；补齐 Git 顶栏、操作面板、Diff 展开、未提交节点呼吸脉冲、冲突与未提交虚线流动、非已提交节点按压缩放、远端 GitHub 状态切换，以及 3D 图谱空态/错误卡与记忆库空交接微动效（均遵循设置页「界面动效」开关）。
- **GitHub 远端全量提交图、红绿 Diff 与读取稳定性修复**：`console-git` 全部 15 个 GitHub HTTP 路由统一改为 `tokio::task::spawn_blocking`（`run_gh_blocking`），防止阻塞 Tokio 工作线程拖慢 `/health`；在线探测升级为代理感知的 `gh::probe_online`（2s 直连 TCP → 环境代理 TCP → 6s `gh api zen`）；`gh::repo_graph` 默认 `limit=0` 分页拉取全量远端历史（单次上限 20 页 / 2000 笔提交，分页读取全量分支并回溯非默认分支历史直至接轨），移除原先 60 笔硬截断；新增 `GET /api/github/repo/commit`（`gh::repo_commit`）返回单笔提交的增删统计与逐文件 patch，前端 `GitHubRepoView` 接入分支标签、弯曲合并连线与底部可全屏展开的红绿差异面板（`GitDiffViewer` 新增 `embedded` 嵌入式无重框模式与 `maxHeight="none"` 统一流畅滚动，修复 Flex 压缩截断行问题）；同时修复空仓 HTTP 409 报错、多分支头遇离线/限流短路、`gh::search_repos` 补 `--`、`gh::classify` 覆盖 Windows/代理断连与空 `stderr` 回退 `stdout` 及 `gh::normalize_remote_url` 兼容尾部 `/`。
- **本地仓库读取性能与 Windows 路径兼容修复**：`console-git` 本地只读命令 `git::git()` 不再同步拉起 `gh auth token` 子进程，`ops::run_with_timeout()` 仅在网络子命令（`fetch` / `pull` / `push` / `clone` / `ls-remote`）注入 `MEM3_TOKEN`；`git::log_graph()` 优雅兼容刚初始化、尚无任何提交（unborn `HEAD`）的本地空仓；`http_api.rs` 新增 `normalize_path_key()` 统一 Windows `/` 与 `\` 及大小写差异匹配（`resolve_registered` / `api_repos_add`），并将 `api_repos` / `api_graph` / `api_status` / `api_show` 迁入 `spawn_blocking`；前端 `GitPage` 不再静默吞掉本地仓库加载错误。
- **全站卡片、弹窗、抽屉与菜单补齐退场动效**：新增 `desktop/src/hooks/usePresence.ts`（`usePresence` 延迟卸载并保留退场数据、`useExitClose` 播完退场再回调 `onClose`，均尊重 `.animations-off` 开关即时卸载）与 `global.css` 退场关键帧（`ucBackdropOut` / `ucModalOut` / `ucMenuOut` / `ucDockedSlideOut` 及退场期间 `pointer-events: none`），覆盖 Git 全部弹窗/抽屉/图例/浮层、全局右键菜单、`QuickStartModal`，以及 `OfficePage` / `MemoryPage` / `MediaPage` / `SettingsPage` 全部业务弹窗。
- **Git 交互细节打磨**：画布节点/分支/工作区右键菜单互斥；未锁定仓库点击节点直接切换焦点；虚拟分支节点支持点击交互；提交详情支持一键复制完整 SHA 与单文件自动展开 Diff；未提交改动抽屉默认 0 勾选并提供显式全选/清空、丢弃二次确认及 `Ctrl+Enter` 快捷提交。
- **记忆库「运行里程」卡片排版修复**：收紧收起态内边距与零间距消除底部多余留白，展开态加宽至 308px 并采用 `repeat(3, minmax(0, 1fr))`、`tabular-nums` 与省略号悬停提示，消除三列数字溢出与换行。
- **日志行可用键盘展开**：带详情的日志行原先只能用鼠标点开，且拖选文字时会误触展开；现在可用键盘操作，拖选不再误触。
- **终端命令不再并发**：原先连按回车会同时执行多条命令、输出交错在一起；现在按顺序执行并显示「运行中」。
- **数字输入框右键菜单失效**：在数字类型的输入框上点右键，原先会抛异常导致菜单完全出不来；现在正常可用。
- **右键复制不再谎报成功**：剪贴板不可用时原先仍提示「已复制」，剪切失败也提示成功；现在如实告知。

### 图谱修复

- **3D 图谱显示陈旧数据**：3D 视图原先靠「节点数量 + 首尾两个编号」判断数据有没有变，中间节点改了标题、状态或类目时会继续用旧缓存，导致同一页里 3D 和 2D 显示的内容对不上；现在按全部节点的内容判断，缓存会正确失效。
- **3D 加载失败可以重试**：3D 引擎加载失败后，原先本会话内再切到 3D 仍报同一个错，只能整页刷新；现在错误提示里多了「重试加载 3D」。
- **3D 悬停提示不再抖动**：悬停提示原先每帧重绘，相机一动就在相邻节点之间跳；现在只在内容变化或明显移动时才更新。
- **3D 单击不再自动弹详情**：3D 视图原先单击 240 毫秒后就弹出详情，而 2D 是双击才打开，两种模式行为不一致、也没法只选中不打开；现在统一为双击打开。
- **键盘可操作**：竞争档与交接的条目卡片原先只能用鼠标点开，现在可用键盘操作，拖选文字时不会误触。记忆库与办公室的弹窗现在打开时焦点会进入弹窗、关闭后回到原来的按钮。
- **端口填写有校验**：原先端口只要是数字就算合法，0、超出范围、或两个端口填成同一个值都能存进去；现在会标红提示并阻止保存。
- **设置页开关可被读屏识别**：主题、关闭提醒、调试模式等开关原先没有开关语义，读屏读不出状态；现在补齐。
- **「全部停止」需要确认**：原先单击就停掉全部托管服务，没有确认也没有撤销；现在要点两次。
- **右键菜单可用键盘**：右键菜单原先打开后焦点不进入、也没有菜单语义；现在焦点自动落在第一项，可用 Esc 关闭。

### 媒体服务开关与启动进度

- **B 站后端和抖音 CLI 默认关闭**：在「媒体账号」页分别启停，不动另一项，也不修改已保存的媒体账号与功能设置。开关控制本次控制面运行，不会在控制面重启时自动打开。抖音缺少 CLI 时会明确提示如何补齐。快速开始、媒体开关和后端统一查找路径，已有数据目录里的抖音 CLI 不用重装；教程也会显示文件应该放在哪里。修复通过抖音后端检查 CLI 版本时传错命令的问题。
- **开屏进度跟随真实启动**：UC 可自行启动本机控制面，只等办公室、记忆库和 Git 就绪；B 站和抖音不参与开屏。核心服务启动失败时提示未就绪项并允许进入工作区，不伪造满格。

### 深浅色切换与界面动效

- **背景音频响应（Windows，默认关闭）**：设置里可以让底部点阵显示微光频谱、让鼠标周围的光晕随声音变化，两种效果可单独开关。可同时跟随 Windows 已启用的多个输出设备（例如耳机和音箱），不再局限于默认输出；接入或拔掉设备后自动更新。在本机计算，不使用麦克风，不录音保存。窗口隐藏或最小化且 WebView 报告不可见时暂停采集，恢复可见后按原设置继续；关闭「界面动效」或退出 UC 会停止采集。补上音频启动重试、频谱事件丢失时的读取补偿，提高底部微光频谱对较弱声音的可见度。

- **切换主题不再硬切**：原先切深浅色时所有颜色瞬间跳变；现在背景、文字、边框、图标一起平滑渐变，图谱画布同步淡出换色再淡入，不会出现界面在渐变而图谱已经换完色的错位。
- **新增「界面动效」开关**（设置页）：这是软件自己的开关，不跟随系统偏好。关掉后主题切换与各类过渡变为瞬时完成，点了立即生效不必保存。默认开启。
- **切换主题时图谱文字不再融进背景**：图谱标签原先跟着画布一起半透明，中间帧文字和背景会糊在一起；现在过渡期间先隐藏标签，淡入完成后再显示。
- **切换图谱不再卡顿**：切换「显示遗忘区」原先会整套重建 3D 渲染器；现在只更新可见性，渲染器不重建。判断数据是否变化的依据也改成内容指纹 —— 后端数据变了前端一定跟着刷新，同时避免了每帧重算。
- **复制在更多环境下可用**：剪贴板写入失败时原先只报错；现在会自动降级到备用写法，两种都失败才提示。

### 许可、构建与文档

- 更新 [第三方来源与致谢](NOTICE.md)，区分 4.0 实际依赖、保留的移植与旧版参考，并统一可选模型缺失时的说明。
- README 新增[可复制给 Agent 的部署指令](README.md#给-agent从零部署统一控制台)：从零检查依赖、构建并启动 Windows 后端和桌面端。不预设已有办公室，也不要求先接宿主或绑定会话。
- README 的快速开始按任务分流；[第一次协作](docs/第一次协作.md)一页讲完启动隔离实例、登记测试成员、发送并读回第一条消息。绑定会话和自动唤醒留到首测通过之后。
- 补回 Rust 办公室的 Gmail 唤醒发信器：默认关闭，沿用旧 OAuth 配置和持久队列，自动退避重试，邮件不包含办公室正文。
- 拆分本机宿主使用指南和插件作者教程，新增 Dot 远程成员的独立教程：Google OAuth、收件事件与分段排错。

- 补齐社区文件、开发指引、首次协作与迁移清单；旧版资料明确标成历史。桌面锁文件改用 npm 官方包源，保留已锁版本和校验值。
- 修复消化与做梦的维护落库：应用成功才算完成，候选版本冲突整批回滚；消化写出新条目并留存原料。新会话的默认开场不自动回复外部平台消息。

- 更新插件标准包与 Codex、Antigravity、DSH 隔离模板，按 Rust 实现区分工具接入、会话绑定、反向唤醒和首轮注入的验收。

- 项目自有代码开源协议由 MIT 切换为 GNU GPLv3（`GPL-3.0-only`），同步更新 `LICENSE`、`package.json`、`rust/Cargo.toml`、`desktop/src-tauri/Cargo.toml`、`NOTICE.md` 与 `docs/distribution.md`。
- 清理 `desktop/package.json` 与 `desktop/package-lock.json` 中残留的开发机绝对路径依赖，并补齐 `tauri:build` 构建脚本。
- README 恢复为项目介绍、功能、架构、安装、模型与接入的顺序；版本变化集中在本文件。
- 补清楚做梦与消化、交接读取范围、内置开场白、空闲收尾、本机插件与远程成员的区别，并给出部署、接入协议与分发检查入口。

### 关闭行为、图谱边数与界面细节

- **「关闭窗口最小化到托盘」开关真正生效**：设置页这个开关原先只是界面上的摆设 —— 关掉它再点关闭，窗口照样只是隐藏到托盘，重启后开关还会自己跳回开启。现在关掉后点关闭会真的关掉窗口（托盘图标仍在，点一下能叫回来），设置也会记住。
- **B 站开关现在真的能存上了**：设置页的 B 站开关原先显示的「私信看守 / 字幕与视频读取 / 对外回复与评论」跟后端配置对不上，点哪个都存不进去（界面会提示「未落盘」）。现在改成后端实际控制的六项 —— 总开关、读私信、看视频、搜索视频、刷首页推荐、扫码登录，每项下面有一行说明；原先那个「对外回复与评论」后端还没有对应能力，先从界面上拿掉了。
- **更改数据根目录需要确认**：数据根目录一改，记忆库、办公室和控制面的数据位置整个换掉，界面会重新加载全部数据；原先改一个字符就直接生效。现在保存时会先弹出确认框，列出原路径和新路径，按 Esc 或点「取消」都不会改动。
- **3D 图谱连线不再糊成一片**：3D 视图原先把全部连线都画出来，节点多的时候透视下互相遮挡成一团；现在平时只画权重较高的那部分，选中或悬浮某个节点时它连的线仍然全部显示。
- **界面圆角统一**：菜单、导航、卡片、二维码等处的圆角原先有 9、11、13、14、16 像素五种写法，现在统一到设计规范里既有的几档，整体观感更一致（单处变化不超过 2 像素）。
- **托盘菜单点外面会自动收起**：右键托盘图标弹出的菜单，点菜单以外的区域或切到别的窗口时会自动关闭，不必再按一次 Esc。

### 工具目录按需取用

- **工具列表不再一次塞全**：记忆库、办公室、B 站、抖音等工具原先每一轮都把完整参数说明发给助手；现在常用的和「查工具用的工具」照常带完整参数，其余只给一句话和参数名，要用时再按名字查单个工具的完整说明。这套在服务端实现，三家宿主拿到的体积一致，不依赖任何宿主自己的折叠插件。以后新增工具不再抬高每轮的开销。

## 4.0 · 2026-12-06 至 2026-12-07

### 架构与桌面端

- 后端替换为 Rust：控制面托管办公室、记忆库、B 站和可选抖音服务；宿主通过统一的 `console-mcp` 使用工具。旧 Node.js 服务与 WPF 壳移出当前源码，宿主插件和它们仍用到的辅助模块保留。
- 新增 Tauri 2 + React 19 桌面端，提供办公室、记忆库、媒体、日志和设置五页。原生桥可直接连接本机后端，不靠 Vite 开发代理转发；独立 Release 构建启用 `--features custom-protocol`。
- 办公室改为动态发现后端成员（零硬编码成员），支持查看宿主工作区和未归档会话、半透明磨砂弹窗绑定和任务改派。新增图片、长消息卡片与成员头像等界面能力。
- 记忆库页面增加图谱、竞争档和交接入口，可查看永久层及其历史，永久层顶部展示内置只读开场白锁定卡片；生命周期阈值可配置。

### 记忆、交接与运行数据

- 内置 Git 管理的开场白与维护提示词：`prompts/opening.md` 编译进 `console-memory`，注入在共享永久层顶部且不占预算、按 `{user}` 称呼渲染；`prompts/maint-digest.md` 与 `prompts/maint-dream.md` 通过 `GET /tasks/:id/prompt` 提供给维护会话，digest 租约对齐为 120 分钟。
- 交接独立于普通知识条目，按工作区与作者区分。永久层继续区分共有内容和成员私有内容。
- 消化与做梦有独立任务书及领取状态；DSH 支持每批维护任务启用全新会话并原生清理旧维护会话。后台维护不等于每次换会话都自动注入交接正文。
- 运行数据与模型分别收进 `local/data/` 和 `local/models/`；整个 `local/` 不进 Git。迁移时请先保留旧版及一致的数据快照。
- 原有情绪词表不再写死在代码里，改从本机读取并保留原评分规则。缺失或无效时仅用任务信号；不随源码或发布包提供词表。

### 宿主与唤醒

- DSH、Codex 和 Antigravity 插件加入 5 分钟单次空闲自动收尾提醒（默认排除 `schoolforbots`、`maintenance` / `维护区`）。
- DSH、Codex 和 Antigravity 插件加入工作区及未归档会话列表上报（`GET /console/workspaces`、`POST /agents/:id/workspaces`），控制面可在插件离线时使用最近的上报快照。
- 办公室继续区分通知对象与投递方式。Dot 的 Rust 实现为可选本地队列，外部邮件桥不是本版自带的端到端能力。
- B 站和抖音沿用分开配置授权；抖音服务默认关闭。实际媒体账号和端到端唤醒须按部署环境单独验收。

### 升级前先看

- [源码部署](docs/deploy.md) · [隔离联调、迁移与回退](docs/rust-integration.md) · [宿主接入](docs/host-and-remote.md)。
- 后端有独立的阶段验收记录，不代表所有旧版边缘行为已对齐。当前 Tauri 配置暂不生成安装包。

## 仓库迁移与旧版更新记录

旧仓库曾误将不应公开分发的内容随源码推送到公开仓库。发现后，我们已将旧仓库转为私有。**当前的 `hyr980/unified-console-public` 是新建的公开仓库**，不是把旧仓库重新公开；这里只发布审核后可公开分发的内容，不导入旧仓库的 Git 提交历史。

以下是迁移前 Node.js / WPF 版本的更新记录，按日期整理。仅保留可以公开的功能与修复说明，不包含此前误公开的内容。这些条目描述的是当时的版本，不代表当前 Rust / Tauri 版的功能状态。

### 2026-12-06 · 旧版维护

- 办公室唤醒拆成「选谁」和「怎么投递」两步，对外行为不变。办公室提及和 B 站私信仍共用唤醒通道，B 站侧继续负责未读判断和组装通知。
- 控制面按实际使用的数据层定位目录，测试可用独立数据根。唤醒验收分为目标判断、反向投递和真实插件端到端验证。见[拆分说明](docs/release-notes-2026-12-06.md)。

### 2026-12-05 · 旧版维护

- B 站日报遇到无效日期时拒绝写入；推荐条数优先取 `limit`，兼容旧版的 `count`；改善配置保存。
- 桌面端按启动和请求类型分别设置超时。DSH 由 B 站私信触发自动换会话时检查交接写入标记，手动新建不受影响。
- 宿主联调和脚本测试使用独立端口，本轮迁移默认在隔离环境验收。见[修复说明](docs/release-notes-2026-12-05.md)。
- 新增本机受管的抖音后端及 `douyin_call` / `douyin_ops`，不影响办公室和记忆库；默认不打开对外写入和 AI 分身。WPF 增加扫码授权、登录状态检测、功能开关及作品和收藏查询。

### 2026-12-04 · 旧版维护

- 办公室补投复用原消息序号，不重复入账。
- Windows 停服时清理后端进程并检查端口是否释放。桌面配置写入失败会提示；配置损坏时保留原文件，不静默覆盖。
