# UC 桌面端

UC 使用 Tauri 2、React 19、TypeScript 和 Vite，代替旧 WPF 界面。六个主要页面是办公室、记忆库、Git、媒体账号、日志和设置。桌面程序通过原生 `backend_request` 连接本机后端；Vite 仅在开发时提供页面，不负责正式桌面程序的后端请求。

## 源码构建

需要 Node.js 22.19+、Rust stable、Windows MSVC 工具、Windows SDK 与 WebView2。

从仓库根目录运行：

```powershell
npm --prefix desktop ci
npm --prefix desktop run build
cargo build --locked --release --features custom-protocol --manifest-path desktop/src-tauri/Cargo.toml
```

也可以在装好前端依赖后直接执行根目录快捷命令 `npm run build:tauri`。

构建产物为 `desktop/src-tauri/target/release/uc-desktop.exe`。当前 `bundle.active=false`，不会生成安装包。仅预览界面可用 `npm --prefix desktop run dev`；正式联调请关掉 Vite 再启动 EXE，核对它连接的控制面和数据根。

前端源码在 `src/`，Tauri 原生桥在 `src-tauri/`。后端和隔离实例配置见[部署指南](../docs/deploy.md)与[联调说明](../docs/rust-integration.md)。
