# Windows 本地部署

> 从 0.1.5 起，默认 Windows 安装包不含抖音后端。安装版请跳过抖音 CLI 引导。下文抖音配置仅适用于另行编译并部署了该后端的源码环境。

## 1. 装好工具并编译后端

安装 Rust stable、Windows MSVC 构建工具与 Windows SDK。用 PowerShell 从仓库根运行：

```powershell
git clone https://github.com/hyr980/unified-console-public.git
Set-Location unified-console-public
# 默认构建（关键词检索）；若需启用语义向量检索，追加 --features console-memory/onnx
cargo build --locked --release --workspace --manifest-path rust/Cargo.toml
cargo test --locked --workspace --manifest-path rust/Cargo.toml --lib --bins
```

> 若仓库位于含中文路径下、编译时遇到构建脚本 `0xc0000142` 错误，可临时将 `$env:CARGO_TARGET_DIR` 指向纯 ASCII 目录（如 `$env:TEMP\uc-rust-target`），编译后再将 `console-*.exe` 拷回 `rust/target/release/`。

## 2. 准备目录并启动

单机首次安装可用下列目录。旧版已经在用时，不要共写数据，也不要抢它的监听端口；先按[隔离与迁移指南](rust-integration.md)在副本上测试。如果搬动二进制，保留各后端程序和控制面在同一个产物目录，并明确设置项目数据与模型目录。

```powershell
$root = (Get-Location).Path
$env:CONSOLE_DATA_ROOT = Join-Path $root 'local/data'
$env:CONSOLE_MODELS_ROOT = Join-Path $root 'local/models'
# 控制面默认只启动办公室、记忆库、Git；B 站与抖音从媒体账号页单独开启。
& ./rust/target/release/console-supervisor.exe
```

在第二个窗口访问 `http://127.0.0.1:19395/health` 与 `/status`（自定端口时替换为测试值；若本机开了系统代理，先设 `$env:NO_PROXY = '127.0.0.1,localhost'`，后端内部请求已自带 `.no_proxy()`）。控制面以 `CREATE_NO_WINDOW` 拉起子进程（不弹黑窗口）。只看到服务名称不算通过：核对监听进程确为本次 Rust 程序、实例 ID 和数据根一致，再在测试数据上检查办公室和记忆库。不要把控制面或内部令牌暴露到公网。模型可选，见[模型指南](models.md)。

## 3. 桌面端与插件

桌面端需要 Node.js 22.19+ 和 [WebView2](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution)。从仓库根目录构建：

```powershell
npm --prefix desktop ci
npm run build:tauri
```

产物会自动同步为仓库根目录的 `UC.exe`。关掉 Vite 再验证桌面程序，确认连到同一个数据目录。若控制面尚未启动，桌面端会按需启动它：
- 抖音服务默认关闭，CLI 不随 UC 分发。把从[抖音开放平台](https://developer.open-douyin.com/forum/synthesize/post/6b11b48ad8bbe09fad62690b)取得的 `douyin-open-cli.exe` 放进**当前 UC 数据目录**的 `douyin\bin\`，再到「快速开始」点「刷新」。查找顺序：显式配置的 `DOUYIN_CLI_BIN`（可执行文件绝对路径）→ 数据目录 → PATH。若显式路径失效，先修正或清除它；修改环境变量后要完全退出并重新启动 UC 和控制面。找到文件后再去「媒体账号」手动开启抖音。
- 首次启动 `UC.exe` 会自动展开三步「快速开始」引导（协助准备可选向量模型、接入宿主 MCP、安装可选抖音 CLI，每个条目给出检测状态与可复制的 Agent 提示词；之后可在「设置 → 常规与外观 → 快速开始引导」重开）。情绪 v3 使用结构化事实状态机，不读取 `emotion-word-vad.json`（旧版 v1/v2 引擎已退役移除）。
- `UC.exe` 持续向控制面续租 `kind=desktop`（每 15s 续一次，TTL 60s），托盘「退出 UC」会立即释放租约，无活跃宿主时满 45 秒后控制面自动停服；直接点击窗口右上角 `×` 会关闭退出 `UC.exe`，无宿主时等待 60 秒 TTL 过期加 45 秒宽限后自动停服。只要仍有任意宿主 `console-mcp.exe` 在线，后端就会继续运行。
- L1 宿主 `console-mcp.exe` 也会自动拉起 `console-supervisor.exe` 并续租 `kind=host`；宿主应按[通用插件标准包](4.0插件标准包/README.md)或[接入指南](host-and-remote.md)配置 MCP 和可选插件，不要从别人电脑拷贝凭据或会话数据库。

## 4. 验证第一次协作

按[第一次协作](第一次协作.md)在测试实例登记两个成员并主动取一条合成消息。要测反向唤醒，再单独装对应宿主适配器。

## 5. 可选扩展（VR 花园）

若安装了 `extensions/vr-garden/`，它作为独立 Cargo 包单独编译，不并入 `rust/Cargo.toml`：

```powershell
Set-Location extensions/vr-garden/console-garden
cargo build --locked --release
Copy-Item target/release/console-garden.exe ../console-garden.exe -Force
```

无需手动双击运行 `console-garden.exe`：在 `UC.exe` 顶部开关或左下角服务浮卡点启动，由 `console-supervisor` 注入目录、凭条与监听地址环境变量拉起。详细开关、局域网鉴权与防火墙说明见 [VR 花园扩展说明](VR花园扩展说明.md)。
