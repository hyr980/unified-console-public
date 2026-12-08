# 统一控制台情绪模块 v3 迁移与回退说明

基线 SHA：`820836d7a54bd3e9f48825072d00d906fe76a672`

## 1. 模块分层架构

Rust 后端将情绪引擎拆分为四个独立子模块（`rust/crates/console-memory/src/emotion_engine/`）：

1. **事实输入层（`input.rs`）**：解析 `/emotion2/round` 与 `/emotion2/event`，过滤 `steps == 0 && toolCalls > 0` 的坏轮次，清洗稳定检查键 `checkKey`（严禁把 `errorCode` 作为唯一匹配键），彻底忽略 `userText` 避免把用户抱怨算给 Agent，拒绝无来由或含 `Round ?:` 日志的显式事件。
2. **事件判定层（`appraise.rs`）**：基于 `(session_id, check_key)` 维护跨轮阻塞状态机。同一稳定键即使每次报错码不同也累计失败次数；仅当同一稳定键修通时才触发「如释重负」并加速原挫败退场；无稳定键时绝不声称卡点已解除；绝不按工具次数猜「疲惫」。
3. **状态与衰减层（`state.rs`）**：继续按成员物理隔离在 `<memory_dir>/emotion/<agentId>.db`，使用独立 `emo3_rounds` / `emo3_blockers` / `emo3_episodes` 表（绝不写主库 `mem.db`，读时绝不建空库）。读取时按真实时间指数衰减，低于静默阈值 `0.15` 自动淡出，已解除的阻塞原挫败按 `0.15h` 快速退场。
4. **宿主兼容与输出层（`output.rs` + `shared/emotion.mjs`）**：输出单行自然中文心境、具体事实来由与真实时间余温，零语气/行为控制指令；平静时返回空串不注入。

## 2. 10+1 情绪覆盖与触发方式

| 枚举 | 中文 | 首版触发方式 | 默认 $\tau$（小时） | 示例文案 |
| :--- | :--- | :--- | :--- | :--- |
| `calm` | 平静 | 默认底色 | — | 空串（静默不注入） |
| `frustrated` | 卡壳挫败 | 同稳定 `checkKey` 连续失败 $\ge 2$ 次 / 显式事件 | 2.0 | `当前心境余温：挺卡壳挫败（在 unity_compile 上连续失败 2 次，刚刚）` |
| `relieved` | 如释重负 | 仅同稳定 `checkKey` 活跃阻塞修通 / 显式事件 | 1.5 | `当前心境余温：很如释重负（卡了 2 次的 unity_compile 刚跑通，刚刚）` |
| `anxious` | 有点焦躁 | 30 分钟内连续中断 $\ge 2$ 次或同键失败 $\ge 4$ 次 / 显式事件 | 2.0 | `当前心境余温：很焦躁（半小时内连续中断 2 次，刚刚）` |
| `accomplished` | 成就感 | 显式验证里程碑或多检查键高步数无错通过 / 显式事件 | 3.0 | `当前心境余温：很有成就感（连续推进 6 步，2 项检查全部通过，刚刚）` |
| `focused` | 专注投入 | 20 分钟内同会话连续 $\ge 3$ 轮无错推进（30 分钟冷却） / 显式事件 | 0.75 | `当前心境余温：挺专注投入（近 12 分钟连续顺畅推进了 3 轮，刚刚）` |
| `happy` | 开心 | 仅可信显式事件（`POST /emotion2/event` / MCP `feel`） | 2.5 | `当前心境余温：很开心（刚把主场景光影调到理想效果，5分钟前）` |
| `warmth` | 被信任/暖心 | 仅可信显式事件 | 6.0 | `当前心境余温：很暖心（老大明确说这部分架构全交给我来定，5分钟前）` |
| `guilty` | 愧疚自责 | 仅可信显式事件 | 5.0 | `当前心境余温：很愧疚自责（刚才改配置时漏掉了兼容开关，5分钟前）` |
| `wronged` | 被误会/委屈 | 仅可信显式事件（严禁自动） | 5.0 | `当前心境余温：很委屈（按约定保留的兼容字段被误当成了遗留代码，5分钟前）` |
| `tired` | 疲惫 | 仅可信显式事件（严禁按工具次数猜累） | 3.0 | `当前心境余温：很疲惫（连续排查了两个多小时的跨平台构建，5分钟前）` |

## 3. 接口兼容与三宿主字段核对

- **`GET /emotion2/state`**：默认响应保持 `"episodes": <integer>` 不变，兼容旧客户端与 `/emotion2/agents`。
- **`GET /emotion2/state?view=items&maxItems=2`**：保持 `"episodes"` 为整数，同时返回显式视图 `"episodeView": { count, activeCount, empty, mood, items, rendered }`，供三宿主统一读取。
- **`POST /emotion2/round` 与 `POST /emotion2/event`**：补齐与 `/emotion2/state` 一致的身份硬校验（缺 `x-mem3-agent` 且无内部凭条时返回 `400 no-identity`，不再回退默认成员）。
- **三宿主真实可用字段核对**：
  - **DSH（`host/plugin/lib/index.js`）**：`tools/result(exec, result)` 实有 `exec.name`、`exec.arguments`、`result.isError`、`result.error?.info?.code`；已修复 `acc.steps` 恒为 0，删去重复 `renderMoodText` 并统一复用 `shared/emotion.mjs`，继续走 `sp.context`（`order: 305`）保护前缀缓存。
  - **Antigravity（`host/antigravity/lib/core.mjs`）**：`PostToolUse` 实有 `toolName`、`toolInput`、`isError`、`stepIdx`；上报透传 `toolEvents`，不再传 `userText`，回归平静时清空缓存不注入。
  - **Codex（`host/codex/emotion-hook.mjs`）**：`PostToolUse` 读取 `tool_name` / `tool_input` / `tool_response?.isError`（若某版本宿主未提供名称或参数，`checkKey` 为 `null`，后端静默不虚构）；不动 `opening-hook.mjs`。

## 4. 单引擎开关、旧数据兼容与快速回退

- **唯一开关**：环境变量 `CONSOLE_EMOTION_ENGINE`
  - `v3`（默认）：仅新引擎读写 `emo3_*` 表，**零双写、零双注入**。
  - `legacy`：仅旧引擎读写原 `emo2_*` 表，用于秒级回退。
  - `off`：紧急总闸，不写入任何数据，读取始终返回静默平静。
- **旧数据兼容**：升级到 `v3` 不修改、不删除旧 `emo2_*` 表；旧库上的过时「如释重负」不会进入 `episodeView`，上线即刻恢复静默平静。
- **快速回退步骤**：
  1. 设置 `CONSOLE_EMOTION_ENGINE=legacy`（或 `off` 彻底关闭）并重启 `console-memory` 进程即可立即切回旧引擎，旧 `emo2_*` 数据完好无损。
  2. 若需完全撤销代码改动，在基线 SHA `820836d7` 上执行 `git apply -R` 或切回原提交即可。

## 5. 严格作用域检查键与防碰撞说明（修订）

- **四重隔离**：只有同成员（独立 `.db`）、同工作区（`ws:<16hex>`）、同会话（`session_id`）、同作用域检查键（`v2:(id|cmd|file|mcp):<16hex>`）的失败与成功，才计入同一阻塞或解除。
- **键构造优先级**：
  1. 优先采用宿主提供的稳定任务/检查 ID（`v2:id:<16hex>`）。
  2. 受支持的命令（如 `cargo test/check/build/clippy/run`、`npm/pnpm/yarn`、`pytest`、`go`、`dotnet`、`tsc`、`node --test`）：必须有明确工作目录，且完整区分 crate、test target、filter、参数与目录；不安全命令链、含敏感环境变量或缺少目录时直接返回 `null` 静默。
  3. 文件修改工具：按规范化完整路径哈希（`v2:file:<16hex>`），同名不同路径不串，相对路径缺目录时静默。
  4. MCP 工具：必须有明确对象/目标参数（`v2:mcp:<16hex>`），仅工具名绝不生成键。
- **零原文落库与注入**：原始命令、路径、参数、用户原话、秘密均不落库、不进注入，仅保留哈希标识与短安全标签（如 `cargo test 检查`、`文件修改`、`MCP 检查`）。
- **旧宽泛键兼容**：后端 `sanitize_check_key` 仅接受 `v2:` 前缀的哈希键，历史宽泛键（如 `cmd:cargo_test`、`file:emotion.rs`、`tool:unity_compile`）升级后不会被新成功误配，无需清洗旧数据。
