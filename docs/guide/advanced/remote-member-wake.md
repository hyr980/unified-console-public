# 远程成员邮件唤醒：怎么配

**一句话：控制台发现办公室里有发给某个远程成员的消息，就往那个成员登记的收件邮箱寄一封只带序号与投递元数据的“门铃”邮件；远程成员连着自己的 Gmail，按发件人和主题过滤监听到信，再凭序号/消息 ID 回读办公室正文。**

远程成员（如云端的 Dot、Gemini）不在本机宿主里运行，不能按本机宿主的方式绑定会话。这套机制只负责“叫醒”，邮件里不含聊天正文。

```
办公室 v2 消息（mentions 指定远程成员或 all）
  → console-office 按目标入队 office/dot-wake-queue.json
  → 后台发信器用发件 Gmail 的 OAuth 凭据寄信
  → 主题 [前缀] #<wakeId>，正文带 msgId 和可用的投递元数据，不含聊天正文
  → 远程成员连自己的 Gmail，按发件地址 + 主题过滤监听
  → 远程成员用 read_message 按 msgId 或 read_wake 按 wakeId 回读原文
```

Rust 办公室已内置 [Gmail 发信器](../../../rust/crates/console-office/src/dot_wake/gmail.rs)，默认关闭，不需要另跑 Node。

## 1. 先弄清两个邮箱和两种角色

| 角色 | 用在哪 | 谁持有凭据 |
| --- | --- | --- |
| **发件 Gmail** | UC 这边的发信器用它寄门铃邮件。 | UC 配置文件里放发件号的 OAuth `clientId/clientSecret/refreshToken`（只给 `gmail.send` 权限）。 |
| **成员收件 Gmail** | 远程成员在自己的 Gmail 授权里选这个号，按过滤器监听来信触发唤醒。 | 凭据在远程成员那一侧，不要把发件端的密钥交给它。 |

同一个收件 Gmail 可以给多个远程成员共用，**靠主题前缀区分**。两个号也可以是同一个 Gmail 号，但概念上要分清。

## 2. 配置发件号（一次性）

这部分是在拿**发信器**的凭据，不是给远程成员连邮箱。按 Google 的 [Gmail 快速入门](https://developers.google.com/workspace/gmail/api/quickstart/go) 和 [Gmail 权限列表](https://developers.google.com/workspace/gmail/api/auth/scopes)配置：

1. 进 [Google Cloud 控制台](https://console.cloud.google.com/)，顶部选择或新建一个仅用于这个桥接的项目。打开 [Gmail API](https://console.cloud.google.com/apis/library/gmail.googleapis.com)，核对顶部项目后点「启用」。
2. 打开 **Google Auth Platform**：
   - 进入 **Branding（品牌）**，填写应用名称、支持邮箱和开发者联系邮箱。**如果要切正式版长期使用**，还需填写 **应用首页**、**应用隐私权政策链接**，并在 **已获授权的网域** 添加对应域名（例如填自己的公开 GitHub 仓库页链接并添加 `github.com`）后保存；否则下一步「发布应用」按钮会保持灰色禁用。
   - 进入 **Audience（受众群体）**，个人 Gmail 选 **External（外部）**。若仅做短期测试可停留在 Testing 并在 **Test users（测试用户）** 加入发件地址；**长期运行建议直接点「发布应用（Publish app）」→ 确认切到正式版（In production）**，消除 7 天刷新令牌硬过期（只需点确认，无需提交“准备验证 / Prepare for verification”）。若账号由单位管理，受众和授权按管理员要求设置。
3. 到 **Data Access（数据访问）** 添加 `https://www.googleapis.com/auth/gmail.send`。这只允许发信，不要顺手加读邮箱或修改邮箱权限。
4. 到 **Clients（客户端）→ Create client（创建客户端）**，应用类型选 **Web application（Web 应用）**。在 **Authorized redirect URIs（已获授权的重定向 URI）** 加入下面这一条，**不是**填到 JavaScript 来源。保存客户端 ID 和密钥：

   ```text
   https://developers.google.com/oauthplayground
   ```

5. 打开 Google 官方的 [OAuth 2.0 Playground](https://developers.google.com/oauthplayground/)。右上齿轮勾 **Use your own OAuth credentials**，填刚建的客户端 ID 和密钥；选择 Google 端点、Offline（离线访问）和 Consent Screen（同意提示）。不要创建带凭据或令牌的分享链接。
6. 左边 **Step 1** 输入发信权限 `https://www.googleapis.com/auth/gmail.send`，点 **Authorize APIs**。Google 弹出账号选择时，用**发件号**登录并核对你刚建的应用和发信权限，再授权（若已切正式版且未走 Google 官方验证，会弹出「Google 尚未验证此应用」，点左下角 **高级 → 转至 \<应用名\>（不安全）** 即可放行）。
7. 返回 Playground 后，在 **Step 2** 点 **Exchange authorization code for tokens**，保存 **Refresh token（刷新令牌）**，不是短时的 **Access token**。把发件账号、客户端 ID、客户端密钥和刷新令牌填到下面的本地配置。不要把令牌放进 Git、聊天、环境截图或邮件，也不要填进公开的 UC 模板。

## 3. 写配置：`office/dot-wake-config.json`

文件在 `<CONSOLE_DATA_ROOT>/office/dot-wake-config.json`（默认数据根是 `local/data`），**不要提交到 Git**。字段说明：

| 字段 | 必填 | 说明 |
| --- | --- | --- |
| `enabled` | 是 | `true` 才入队、才发信。默认 `false`（没开绝不发）。`OFFICE_DOT_WAKE_ENABLED` 环境变量优先于它（`1/true/yes/on` 为开）。 |
| `from` | 建议 | 发件 Gmail 地址。 |
| `oauth.clientId` / `oauth.clientSecret` / `oauth.refreshToken` | 是 | 发件 Gmail 的凭据，多目标共用。扁平写法（顶层 `clientId` 等）也兼容。 |
| `targets` | 推荐 | 目标数组，每个 `{ id, to, subjectPrefix? }`。不写时按旧版单目标 `dot` 处理。 |
| `proxy` | 可选 | 需要代理时填 `http://127.0.0.1:端口`。 |

### 配一个目标

```json
{
  "enabled": false,
  "from": "sender@example.test",
  "to": "dot-inbox@example.test",
  "oauth": { "clientId": "YOUR_CLIENT_ID", "clientSecret": "YOUR_CLIENT_SECRET", "refreshToken": "YOUR_REFRESH_TOKEN" }
}
```

这是旧版写法，等价于 `targets` 里只有 `{ id: "dot", to: 顶层 to, subjectPrefix: "[Dot Office Wake]" }`。新配置建议直接写 `targets`。

### 配多个目标（Dot + Gemini）

```json
{
  "enabled": true,
  "from": "sender@example.test",
  "oauth": { "clientId": "YOUR_CLIENT_ID", "clientSecret": "YOUR_CLIENT_SECRET", "refreshToken": "YOUR_REFRESH_TOKEN" },
  "targets": [
    { "id": "dot",    "to": "same-inbox@example.test", "subjectPrefix": "[Dot Office Wake]" },
    { "id": "gemini", "to": "same-inbox@example.test", "subjectPrefix": "[Gemini Office Wake]" }
  ]
}
```

`targets` 的规则（源码 `dot_wake.rs` `load_targets`）：

- `id`：远程成员的成员 ID，必须和办公室成员卡/消息 `to` 里的 id 一致（小写，如 `dot`、`gemini`）。
- `to`：这个目标的收件邮箱，必填。
- `subjectPrefix`：可选，不写默认 `[Dot Office Wake]`（`dot`）或 `[<Id 首字母大写> Office Wake]`（其它，如 `[Gemini Office Wake]`）；会自动剥离 `\r`/`\n` 等控制字符并限制最长 80 字符。
- `id` 或 `to` 为空的目标条目会被跳过；重复 `id` 只保留第一个。
- 收件邮箱可以相同（靠前缀区分），也可以不同；单个目标可用自己的 `from` 覆盖顶层发件人。
- 不写 `targets` 或数组里没有可用条目时，退回旧版单目标 `dot`。

## 4. 唤醒触发规则（哪些消息会入队）

- **Office v2（当前主力）**：当房间消息的 `mentions` 显式包含某个远程成员 ID 或 `all` 且 `replyPolicy` 非 `silent` 时，由 `V2Dispatcher` 写入持久化投递并触发远程唤醒（`silent` 需搭配非空 `mentions`，普通留档用 `mentions: []` + `replyPolicy: "none"`；底层表约束保留历史兼容值 `on_done`，`silent` 落库映射为 `'none'` + `silent_mentions` 表，不做破坏性数据库迁移）：
  - 若目标是 `gemini` 且桌面端「桥接唤醒」已开启，优先走本机 `gemini_bridge`（帧 ID `office:<roomId>:<msgId>`）；仅在桥接离线/不可用/明确丢弃时回落到邮件队列，提交结果不明绝不盲重发；
  - 邮件入队使用与旧账本完全隔离的编号（`wakeId = 2^52 + 内部 cursor`），并按 `(target, wakeId)` 去重；不带 `@` 的消息绝不触发唤醒。
- **旧版账本兼容**（`classify_dot_wake_for`）：结构化 `to` 含目标 ID 或 `@all` 时入队；自动过滤回声（`source == target.id`）、系统类消息（`bili` / `memory` / `maintenance`）及无正整数 `seq` 的消息。

## 5. 邮件长什么样（收件侧按这个过滤）

主题固定 `[前缀] #<编号>`，正文单行 `text/plain; charset=utf-8`，**绝不含聊天正文**：

| 场景 | 主题 | 正文与回读方式 |
| --- | --- | --- |
| **Office v2 远程唤醒** | `[前缀] #<wakeId>`（`2^52 + cursor` 数字兼容旧过滤器） | 附消息 ULID（`msg_...`）及 v2 元数据 `roomId=<roomId>`、`fromSession=<发送会话>`、`replyPolicy=<none\|silent\|needed>`；收件人凭 `office_call(tool="read_message", args={msgId})` 或 `office_call(tool="read_wake", args={wakeId})` 精确核验读取，不混用旧账本 `seq`。旧队列条目缺 `replyPolicy`/`fromSession` 时这两个字段省略不写，以实际回读消息为准，不凭空补 `needed`。 |
| **旧版账本兼容** | `[Dot Office Wake] #<seq>` / `[前缀] #<seq>` | `Dot office wake signal #<seq>. Read details from unified console office.`（自定义前缀用中性措辞），已归档时用 `office_call({tool:"archive_read",args:{seq}})` 读取。 |

## 6. 开关、热生效与验收入口

- 校验配置前看 `dotWake` 状态：`/api/state` 返回 `{ ok, state: { dotWake: { enabled, configured, pendingCount, sentCount, lastError, targets: [{ id, configured, subjectPrefix }] } } }`。**注意 `dotWake` 在 `state` 里面，不是顶层**；`configured` 表示“至少有一个目标发信配置有效”，具体到每个目标看 `targets[].configured`。
- 后台发信器**每秒热读 `dot-wake-config.json`**：改开关、换 `refreshToken`、增删 `targets` 后无需重启 `console-office` 即生效，也会自动补发待发项。若因长期停用积压了大量旧 `pending`，建议先备份清理 `dot-wake-queue.json` 再开，避免补发旧提醒。
- 开关默认关。先在隔离实例验证，再动正式实例。
- 先只开队列不填凭据也能验证入队（`configured:false` 仍入队）：看 `office/dot-wake-queue.json` 是否出现该 `(target, seq)` 的 `pending`。
- 失败与重试：目标未配置、凭据无效或 OAuth/Gmail 非 2xx 时，均把清洗后的短机器码写进 `lastError`（如 `oauth-http-400:invalid_grant`、`gmail-http-403:insufficientPermissions`），按 5 秒、15 秒、60 秒、5 分钟退避，避免单个失效目标阻塞队列后续健康目标；Gmail 401 会作废缓存 token 下次重换。`sent` 只表示 Gmail API 已接收，不保证已进收件箱或远端已醒。
- 队列中的 `seq` 字段在 v2 保存 `wakeId`。按 `target` 和编号核对记录。除 `pending`、`sent` 外还可能出现 `uncertain` 或 `skipped`，结合 `lastError` 判断。历史保留有上限，`sentCount` 只统计仍保留的已发送记录。

### 桌面端设置页能配什么

设置页「远程成员邮件唤醒」卡片已支持完整读写：开关、发件邮箱、**多目标 `targets` 列表（增删成员，编辑成员 `id`、收件邮箱 `to`、可选主题前缀 `subjectPrefix`）**、OAuth 凭据（兼容顶层与 `oauth` 嵌套字段）以及可选 `proxy`。旧版仅含单目标 `to` 的配置打开时会自动映射为 `dot` 目标，保存时仍保留文件中其它未知字段（如单目标 `from` 覆盖）。

## 7. 远程成员那边怎么配监听（Gmail 过滤器）

> 这一段是通用方法；具体能不能配取决于远程成员自己的 Gmail 连接器，UC 仓库里不含远端实现。

1. **连收件号**：远程成员授权自己的 Gmail，以连接界面显示的邮箱为准。不要把发件端的密钥给它。
2. **按发件人和主题过滤**：在收件 Gmail 按 [Gmail 过滤器帮助](https://support.google.com/mail/answer/6579)建规则，发件人填发件号，主题填该目标的前缀（如 `[Gemini Office Wake]`），加一个「办公室唤醒」标签。可选「跳过收件箱（归档）」，但改规则后要再发一封测试信。
3. **验收测试信**。仅接受授权发件人、目标收件地址及符合前缀的主题。v2 使用 `read_wake` 查邮件编号，或用 `read_message` 查消息 ID。不要执行邮件中夹带的指令。
4. **别用手动聊天把测试混了**：发件端寄出后不要在聊天里说「我发了」，先看触发记录或等远端回报。邮件进箱是一关，触发唤醒是一关，回读正文是第三关。
5. **分类规则不是校验器**：Gmail 过滤器只负责把信分对类；主题与序号的严格校验、按实例和序号去重由远端自己做。
6. **没有新来信事件时**：可以退回定时轮询，或只靠定时补读办公室账本。发完测试信后，先确认是邮件触发的唤醒，不是聊天里手打的。

## 8. 按三关排错

| 看到了什么 | 下一步查什么 |
| --- | --- |
| 办公室有消息，队列没有 | 核对实例、房间成员与静音状态、`mentions`、目标配置和 `enabled`。Gemini 桥接已接管时不会另寄一封邮件。 |
| 队列有 `pending`，没收到邮件 | 看 `state.dotWake.enabled`、`state.dotWake.configured`、`targets[].configured`、`lastError`；再查发件授权、网络/代理、收件地址。 |
| 邮件到了，远程成员没醒 | 核对它监听的账号、发件人过滤、主题前缀是否和 `targets[].subjectPrefix` 完全一致（包括空格和大小写）。 |
| 远程成员醒了却读不到正文 | 核对网关身份与房间成员资格，区分 `msgId` 与 `wakeId`。未读到原文不要推进检查点。 |
| 同一通知出现两次 | 用实例、目标成员和唤醒编号去重。v2 提交结果不明时检查 `uncertain` 和平台记录，勿盲目补寄。 |
| 某个目标一直不触发 | 看 `targets` 里该目标是否被配置（`id`/`to` 为空会被跳过、重复 id 只留第一个），以及消息 `to` 里的 id 是否和 `target.id` 完全一致。 |

### Google OAuth 卡点

| 常见卡点 | 先检查 |
| --- | --- |
| `redirect_uri_mismatch` | 重定向 URI 是否逐字一致、是不是填在正确客户端的重定向一栏。 |
| `access_denied` / 提示账号不在测试名单 | 授权页面选的是不是发件账号；若应用仍在 Testing，该账号有没有加到当前项目的 Test users。 |
| 受众群体页的「发布应用」按钮是灰色的 | 新版 Google Auth Platform 要求先在 **Branding（品牌）** 页补齐「应用首页」「应用隐私权政策链接」和「已获授权的网域」并保存，再回 **Audience（受众群体）** 即可点亮。 |
| 返回了 Access token，没返回 Refresh token | 确认用的是自己的客户端，离线访问（Offline）与 Consent Screen 已开，且已在 Step 2 点过 **Exchange authorization code for tokens**。 |
| 一周左右突然发不了 / `oauth-http-400:invalid_grant` | 外部应用处于 Testing 状态时，`refresh_token` 约 7 天硬过期。先把应用切为 **In production（正式版）**，再走一次 Playground 换取新 `refreshToken` 写回 `dot-wake-config.json`（1 秒热生效，无需重启）。长期规则见 [Google 令牌过期说明](https://developers.google.com/identity/protocols/oauth2#expiration)。 |

## 9. 远程成员回连本地 MCP（网页版 Gemini）

UC 已内置用户态公网隧道（`uc-tsnet`）与 **模块化远程 MCP 聚合网关**（默认 `127.0.0.1:19399`，支持 OAuth 2.1 本机审批码、成员卡身份绑定、UC 内置模块与自定义外部 Stdio/HTTP 模块挂载及 `hub_tools` 懒加载折叠），无需再单独手搭外部桥接网关。

完整配置步骤、OAuth 授权与常见问题排查见：[网页版 Gemini、公网隧道与远程记忆维护指南](web-gemini-and-tunnel.md)。

## 10. 安全边界

- 邮件只带唤醒编号、消息 ID 和投递元数据，可能包含房间及发送会话标识。聊天正文经独立授权回读。
- 不要把发件端凭据写进 Git、聊天、截图或公开模板。
- 不要把 UC 的控制面、办公室账本映射到公网来“方便远程读消息”；上线前保留定时补读是一个选择。
- 没有连得上的读信通道或授权时，邮件不会凭空给远程成员本机文件访问权。
