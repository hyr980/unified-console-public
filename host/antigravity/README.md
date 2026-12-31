# Antigravity 宿主适配器（Rust v2）

当前唯一运行时为 console-mcp，使用 --antigravity-host，回调默认 127.0.0.1:19392；生命周期 Hook 使用 --antigravity-hook。Windows 安装器生成 run-hook.cmd，并清理旧 hook-shim.mjs。

- 安装/升级：运行安装目录的 Antigravity 接入工具或 scripts/bundle/install-host-plugin.mjs --host=antigravity。Node 只用于安装/配置；日常运行不依赖 Node。
- 安装器必须验证 --probe-antigravity-host 返回 uc-antigravity-host-v2，缺失则终止，保持现有配置，不回退 Node。
- 同一数据根、同一成员的明确记忆采集/召回选择保留，新安装默认关闭。
- [通用宿主接入模板](../../docs/guide/host-templates/README.md)；实现位于 rust/crates/console-mcp/src/agy_host。
- 旧 Node 源码归档至同级 legacy-node-antigravity，不进入当前安装包，不自动回退。
