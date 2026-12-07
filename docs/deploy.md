# Windows 本地部署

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
$env:CONSOLE_ENABLE_DOUYIN = '0'
& ./rust/target/release/console-supervisor.exe
```

在第二个窗口访问 `http://127.0.0.1:19395/health` 与 `/status`（自定端口时替换为测试值）。只看到服务名称不算通过：核对监听进程确为本次 Rust 程序、实例 ID 和数据根一致，再在测试数据上检查办公室和记忆库。不要把控制面或内部令牌暴露到公网。模型可选，见[模型指南](models.md)。

## 3. 桌面端与插件

桌面端需要 Node.js 22.19+ 和 [WebView2](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution)。从仓库根目录构建：

```powershell
npm --prefix desktop ci
npm run build:tauri
```

产物会自动同步为仓库根目录的 `UC.exe`。关掉 Vite 再验证桌面程序，确认连到刚才那套实例；`UC.exe` 持续向控制面续租 `kind=desktop`（托盘退出时释放），L1 宿主 `console-mcp.exe` 也会自动拉起 `console-supervisor.exe` 并续租 `kind=host`，当所有租约释放且满 45 秒无新租约时控制面会自动停服。宿主应按[通用插件标准包](4.0插件标准包/README.md)或[接入指南](host-and-remote.md)配置 MCP 和可选插件，不要从别人电脑拷贝凭据或会话数据库。

## 4. 验证第一次协作

按[第一次协作](第一次协作.md)在测试实例登记两个成员并主动取一条合成消息。要测反向唤醒，再单独装对应宿主适配器。
