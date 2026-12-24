# 给 Agent：从零部署统一控制台


第一次安装？把下面整段复制给能操作你这台 Windows 电脑的 Agent。

```text
请在我的 Windows 电脑上从零部署并启动统一控制台（UC）：
https://github.com/hyr980/unified-console-public

我刚看到 README，没有现成的 UC 实例。请直接执行部署，不要只回一份命令清单。先确认你能操作目标 Windows；如果你只在云端运行，别装到云端，也别把云端的 127.0.0.1 当成我的电脑。

1. 检查 Git、Rust stable、MSVC C++ 构建工具、Windows SDK；桌面端还需要 Node.js 22.19+ 和 WebView2。已有的工具不重复安装，缺的从官方渠道补齐；需要管理员权限或手动确认时，告诉我具体卡在哪一步。

2. 把仓库克隆到新的、可写的本地目录。进入仓库根目录，按 docs/guide/advanced/deploy.md 从当前源码构建后端（如需启用语义向量检索，追加 `--features console-memory/onnx`）：
   cargo build --locked --release --workspace --manifest-path rust/Cargo.toml

3. 在仓库下用 local/data 和 local/models 保存数据，别用临时目录。把 CONSOLE_DATA_ROOT、CONSOLE_MODELS_ROOT 设为这两个目录的绝对路径。确认端口空闲；发现已有实例或端口被占用时不要停旧进程、改旧配置或共用数据，给新实例换端口。保持两个可选媒体服务关闭，设置 OFFICE_DOT_WAKE_ENABLED=0，从 rust/target/release/ 启动 console-supervisor.exe（或直接用 L1 console-mcp.exe 自动拉起）。用本机 /health 和 /status 验证 allReady、实例 ID 和 dataRoot，确认通的是刚启动的这一套。

4. 构建并打开桌面端。保持与后端一致的 CONSOLE_PORT，再从仓库根目录依次执行：
   npm --prefix desktop ci
   npm run build:tauri
   打开仓库根目录生成的 UC.exe，确认办公室和记忆库页面能加载。若没有图形桌面，先交付已验证的后端，把桌面端标为未验证。

5. 部署结束后保留服务运行，告诉我安装目录、桌面程序路径、控制面地址、已验证的结果，以及下次怎么启动。首次安装不要求配置模型、加入办公室、绑定会话、改宿主 MCP 或连接任何外部账号；这些等我提出再做。
```
