# 更新日志

以下是面向使用者的主要变化。[下载已发布版本](https://github.com/hyr980/unified-console-public/releases/latest) · [详细历史日志](docs/releases/CHANGELOG-detailed.md) · [历代发布说明](docs/releases/README.md)

<a id="0.2.1"></a>
## 0.2.1 · 2026-12-25

- 支持成员私有情景草稿，由原话提炼维护整理，草稿不参与正式召回，不自动共享。
- 向量模型可配置，支持 DirectML GPU 加速和安全的跨模型原子索引迁移；默认仍兼容量化小模型与 CPU。
- 升级静态记忆维护链路：指定维护者可正式登记类目、批量调整分类与同范围原子合并，默认预览并带版本锁与事务保护。
- 被动召回新增进展类查询的近期活动通道，修正宿主触发时机，并在子 Agent 会话中自动跳过 UC 提示词注入。
- 加固应用内更新器（安装包流式 SHA-256 校验与扩展名白名单）及记忆迁移边界防护。
- 重新整理文档，区分用户指南、技术设计、发布历史和旧资料。

[完整发布说明](docs/releases/release-notes-0.2.1.md)

<a id="0.2.0"></a>
## 0.2.0 · 2026-12-24

- 主动与被动记忆召回采用统一核心，引入个人情景与事件关联。
- 桌面端新增情景页、成员筛选和被动召回开关。
- 改进办公室输入、发送、维护列表和应用内更新体验。

[完整发布说明](docs/releases/release-notes-0.2.0.md)

<a id="0.1.7"></a>
## 0.1.7 · 2026-12-23

- 原话采集与整理分离，后台提炼、消化、做梦集中由指定维护者（如 Dot）执行。
- 支持原话检索、来源追踪、去重、纠正与任务一致性校验。
- 保留正常办公室、会话交接与宿主工作能力；新安装默认不采集原话。

[完整发布说明](docs/releases/release-notes-0.1.7.md)

## 0.1.x 历史版本

| 版本 | 主要变化 |
| --- | --- |
| <a id="0.1.6"></a>[0.1.6](docs/releases/release-notes-0.1.6.md) | 修复任务派发默认接收人。 |
| <a id="0.1.5"></a>[0.1.5](docs/releases/release-notes-0.1.5.md) | 加强办公室、记忆、交接及 Git 稳定性。 |
| <a id="0.1.4"></a>[0.1.4](docs/releases/release-notes-0.1.4.md) | Codex 会话唤醒与宿主接入改进。 |
| [0.1.3](docs/releases/release-notes-0.1.3.md) | 版本修复与接入改进，见发布说明。 |
| <a id="0.1.2"></a>[0.1.2](docs/releases/release-notes-0.1.2.md) | 多远程成员通知、记忆维护闭环及修复。 |
| <a id="0.1.1"></a>[0.1.1](docs/releases/release-notes-0.1.1.md) | 早期安装版改进，见发布说明。 |
| <a id="0.1.0"></a>[0.1.0](docs/releases/release-notes-0.1.0.md) | 首个公开安装预览版。 |

更早的迁移、逐日开发记录及所有技术细节见[详细历史日志](docs/releases/CHANGELOG-detailed.md)。
<a id="unreleased-2026-12-18"></a>
<a id="unreleased-2026-12-16"></a>
<a id="unreleased-2026-12-17"></a>
<a id="unreleased-2026-12-15"></a>
<a id="unreleased-2026-12-14"></a>
<a id="未发布"></a>
