# UC 桌面端

UC 桌面端使用 Tauri 2、React 19、TypeScript 和 Vite。内置办公室、记忆库、媒体账号、浏览器、公网隧道、用量、Git、日志与终端、设置九个页面。安装 VR 花园扩展后可进入对应页面。入口见 [App.tsx](src/App.tsx)。

桌面程序通过原生 `backend_request` 连接本机内置后端，通过 `extension_request`（向控制面动态查询并缓存扩展端口）连接可选扩展；Vite 仅在开发时提供页面与 `/proxy/*`兜底代理，不负责正式桌面程序的后端请求。

## 源码构建

需要 Node.js 22.19+、Rust stable、Windows MSVC 工具、Windows SDK 与 WebView2。

从仓库根目录运行：

```powershell
npm --prefix desktop ci
npm --prefix desktop run tauri:build
```

`tauri:build` 会先执行 `tsc -b && vite build`，再带 `--features custom-protocol` 编译 `desktop/src-tauri/Cargo.toml`（内嵌 `dist/` 静态资源，不生成安装包；若省略 `custom-protocol` 特性，产物会尝试连 Vite 开发端口导致白屏/拒绝连接）。也可以在装好前端依赖后直接执行根目录快捷命令 `npm run build:tauri`，自动将 `desktop/src-tauri/target/release/uc-desktop.exe` 同步到仓库根目录 `UC.exe`。

仅预览界面可用 `npm --prefix desktop run dev`；正式联调请关掉 Vite 再启动 `UC.exe`，核对它连接的控制面和数据根。

前端源码在 `src/`，Tauri 原生桥在 `src-tauri/`。后端和隔离实例配置见[部署指南](../docs/guide/advanced/deploy.md)和[联调说明](../docs/guide/advanced/rust-integration.md)。
