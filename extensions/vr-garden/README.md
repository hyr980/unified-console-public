# 《共在之境》VR 花园扩展（`extensions/vr-garden/`）

统一控制台（UC）的可选 DLC 扩展包。未安装时 UC 界面与 MCP 零痕迹；默认不自启动、不占端口；删除整个 `extensions/vr-garden/` 目录即彻底卸载，不影响主仓编译与运行。

完整架构、全部 HTTP 接口、MCP 契约与桌面端交互细则见主仓文档 [VR 花园扩展说明](../../docs/VR花园扩展说明.md)。

## 目录清单

| 路径 | 用途 |
| --- | --- |
| `extension.json` | 扩展清单（`id: "vr-garden"`、`entry: "console-garden.exe"`、`defaultPort: 19390`、`healthPath: "/healthz"`） |
| `scene-map.json` | 从 Unity 场景提取的 1:1 真实花园几何（48 点可行走边界、16 个旋转建筑区、30 个座位等）；可在 `data/scene-map.json` 覆写 |
| `console-garden.exe` | 后端可执行文件（由 `console-garden/` 编译后拷至此目录） |
| `console-garden/` | 独立 Rust Cargo 包（不属于 `rust/Cargo.toml` workspace） |
| `workers/` | 模型子进程入口（`speech_output/` 与 `speech_input/` 已接通、`motion/` 仍占位；默认全关，热开关即时生效，详见 [`workers/README.md`](workers/README.md)） |
| `models/` | 模型权重目录（不进 Git、不随包分发，需自行放入 `speech_input/`、`speech_output/`、`motion/`） |
| `data/` | 运行期数据（`garden.db`、`switches.json`、`voices.json`、`voices/{builtin,custom}/`），首次启动自动创建 |
| `workspace/` | 花园长会话共用工作目录，首次启动自动创建 |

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

## 本地编译与测试

```powershell
$env:NO_PROXY = '127.0.0.1,localhost'
Set-Location extensions/vr-garden/console-garden
cargo test
cargo build --locked --release
Copy-Item target/release/console-garden.exe ../console-garden.exe -Force
```
