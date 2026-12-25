# UC 0.3.1 · Windows x64

安全与稳定性维护更新。升级前请先备份数据目录并退出旧版 UC；安装版与开发版应使用独立的数据目录。

## 主要更新

- **远程 MCP 与 OAuth 2.1 加固**：
  - OAuth 同意页新增本机所有者审批码（`<dataRoot>/remote-mcp/owner-consent.key`）与防嵌入响应头，维护客户端白名单默认 fail-closed。
  - 远程标准工具包为 `memory_call` 与 `office_call` 补齐严格子工具白名单；`/oauth/token` 强制校验 `client_id`、`refresh_token` 启用重放全量吊销并在刷新时复验白名单。
  - `tokens.json` 跨进程读写统一加 OS 排他文件锁并收紧 Windows DACL；内存与落盘令牌数量及动态注册速率均有硬上限。
- **公网隧道来源绑定与生命周期防孤儿**：
  - 公开来源绑定优先使用固定配置 `publicBaseUrl`；未配置时仅信任携带运行期共享密钥且由 `uc-tsnet` 注入规范节点 FQDN 的请求，且该密钥严格仅发往 UC 监管的标准 MCP 网关精确回环目标（普通本地转发与自定义/私人 MCP 均不接收，响应与重定向头强制剥离；控制端无法确认清空时拒绝替换或强制隔离隧道）。
  - `uc-tsnet` 新增同 `state-dir` 非阻塞 OS 排他锁防止多实例/孤儿竞争（不同隔离目录互不阻断）；热重载原子切换并串行化，控制令牌改为环境变量传参且空令牌 fail-closed，封锁全部 6 个内部服务端口与自身控制端口。
  - 桌面端校验 Windows Job Object 绑定结果并在失败时回滚，统一退出/更新/真关窗异步资源清理，并改为异步有界脱敏 `stderr` 消费。
- **内嵌浏览器、桌面安全与用量统计**：
  - 桌面端 CSP 移除 `script-src 'unsafe-inline'`；Windows 内嵌浏览器前进/后退改用原生 `ICoreWebView2::GoBack()`/`GoForward()`，并通过原生 WebView2 `SourceChanged`/`HistoryChanged` 与页面加载事件实时同步外层地址栏真实 URL 及前进/后退可用态（带单调实例/序号守卫、编辑态草稿隔离；真实导航至 `about:blank`、非 HTTP 页面或源读取未知时立即清除旧 HTTP 来源且不写入历史，外部打开仅使用真实已提交 HTTP(S) 网址）。
  - 修复托盘恢复后子视口保持隐藏、弹窗异步遮挡、代理热切脏状态及历史记录并发清空复活。
  - `/api/usage` 与 `/api/context` 补齐写鉴权、并发锁、7 天严格剪裁、512 上限与真日历日期校验；统一热力图本机时区与上下文环会话隔离。
  - 宿主子代理提示词过滤新增 `SQLITE_BUSY` 未知态安全不注入与已验证主会话缓存，补全 DSH 钩子覆盖。
- **静态记忆维护、许可与打包门槛**：
  - 解除静态类目与合并接口的硬编码维护者限制，补齐 `/pending` 过滤与活动维护任务保护（沿用既有表结构与 `audit` 指纹 + 外部备份策略，不改动数据库表结构）。
  - 补齐 `tauri-plugin-single-instance 2.5.5` 随包许可与 `NOTICE.md` 声明；修正 `0.3.0` 发布说明链接；构建卡口升级为 `uc-tsnet.exe` 源码指纹与新鲜度硬校验。

## 验收与边界

已完成隔离单元测试、跨进程锁与故障回滚回归、隔离生命周期实测、全量构建与安装包解包核对。Windows 实机验证了后端单模块启停、远程成员归属、内嵌浏览器链接跳转、原生前进/后退、空白页地址及重定向同步、既有授权隧道恢复。干净无开发环境 Windows 机器上的首次安装/覆盖升级/卸载，以及标准远程 MCP 的真实外网 Web Gemini OAuth 首次授权联调仍需按实际环境验证。公网暴露前请务必核对路由与授权。

- [远程 MCP 接入指南](https://github.com/hyr980/unified-console-public/blob/v0.3.1/docs/guide/advanced/web-gemini-and-tunnel.md)
- [记忆库指南](https://github.com/hyr980/unified-console-public/blob/v0.3.1/docs/guide/memory.md)
- [第三方来源与致谢](https://github.com/hyr980/unified-console-public/blob/v0.3.1/NOTICE.md)

UC 本体采用 GPL-3.0-only；第三方组件各自遵循随附许可。Windows x64 安装包 SHA-256：27798473B1B227856BA0348C781279AC009D50FB8B6BA484BB04404647800B5D。
