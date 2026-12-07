# 安全策略

当前公开维护分支是 `main`（Rust / Tauri）。重构前快照只供历史参考，不接收修复。

## 私下报告

请在本仓库的 [Security Advisories](https://github.com/hyr980/unified-console-public/security/advisories) 中选择 **Report a vulnerability**。说明受影响的版本或提交、系统、影响范围和用合成数据观察到的问题。不要在公开 Issue 放入凭据、账号数据、真实会话、记忆库正文或尚未修复问题的可利用细节。如果入口不可用，可先在 Issue 请求开通私下联系渠道，不披露问题细节。

## 部署边界

UC 针对受信的 Windows 本机环境。成员 ID 用于署名和业务路由，不是独立的用户认证；不要在公网暴露本机 HTTP、回调、账本或内部令牌。远程成员仅通过另行授权的通知和读取通道接入。
