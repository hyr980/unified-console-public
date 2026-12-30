# 参与开发

当前 `main` 使用 Rust 后端和 Tauri 2 / React 桌面端。第一次来从 [README](../README.md) 开始，环境准备和构建选项见 [Windows 部署](../docs/guide/advanced/deploy.md)。

## 验证改动

在独立检出目录，从仓库根用 PowerShell 执行。确保本地测试请求不被代理：

```powershell
$env:NO_PROXY = 'localhost,127.0.0.1,::1'
cargo test --locked --workspace --manifest-path rust/Cargo.toml --lib --bins
npm --prefix desktop ci
npm --prefix desktop run build
```

上面只跑不依赖历史测试机资产的 Rust 单元测试。若要跑 HTTP 集成测试，运行 `cargo test --locked --manifest-path rust/Cargo.toml -p console-memory --test memory_e2e` 与 `cargo test --locked --manifest-path rust/Cargo.toml -p console-office --test office_e2e`，这两套自行建临时数据和监听端口。不要在日用机不加筛选地运行所有历史向量测试；部分依赖旧路径、实际模型或旧库。

只改后端可用 `-p console-memory` 或对应 crate；只改桌面 Web 部分可只跑两条 npm 命令。要验证原生桌面端，再跑 `npm run build:tauri`。锁文件使用 npm 官方包源，不需要为本项目更改系统或全局 npm 配置。

联调使用 [独立端口和测试数据](../docs/guide/advanced/rust-integration.md#本地构建与隔离)。不要指向已有记忆库、办公室账本、登录态或会话。功能未实测就写明，不把成功编译当作宿主接入已通过。

## 提交

从 `main` 切分支，说明动机、行为变化和验证命令。改接口时同时更新示例和测试。勿提交本地数据、模型、真实地址和构建产物。当前项目自有代码的许可见 [LICENSE](../LICENSE)，是 GPL-3.0-only；第三方条款另见 [NOTICE](../NOTICE.md)。
