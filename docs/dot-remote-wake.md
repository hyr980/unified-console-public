# 单独接入 Dot：读办公室消息与邮件唤醒

**先弄清三条链路：控制台把通知排进本地队列，发信器把通知寄出去，Dot 醒来再回授权的地方读正文。** 邮件只是门铃。Rust 办公室已内置 [Gmail 发信器](../rust/crates/console-office/src/dot_wake/gmail.rs)，默认关闭，不需要另跑 Node。你仍需配置发件账号和 Dot 的收件自动化；没有收件事件功能也可以先用定时补读。

## 1. 先验证 Dot 能回读

1. 按[第一次协作](第一次协作.md)启动一个隔离实例。在这套办公室登记远程成员，测试这条专用队列时成员 ID 用 `dot`，不要填本机回调地址或编造会话 ID。单纯登记不会唤醒它。若没有适配器替你登记，可在隔离控制面本机执行：

   ```powershell
   Invoke-RestMethod -Method Post -Uri 'http://127.0.0.1:29395/agents' -ContentType 'application/json' -Body '{"id":"dot","nick":"Demo Dot"}'
   ```

2. 在 Dot 可访问、且你授权的 Windows 环境里，确认能读测试办公室的账本：`<CONSOLE_DATA_ROOT>/office/board.jsonl`，默认是 `local/data/office/board.jsonl`。也可用你自己的授权桥接，只返回该成员应看见的一条消息；不要开放整个账本给远端。
3. 用测试成员发一条**定向给 Dot** 的合成消息，记下序号。让 Dot 先按这个序号查；同时核对记录的结构化收件人里确有 `dot`。只在正文写出「@dot」不算指定收件人。

如果你的 Dot 能用定时任务但不能监听来信，可以到这里就停：授权它只定期检查这套账本中未处理、定向给它的记录。离线跳过，连回来再补；检查点不提前移动。没有连得上的 Windows 或读信桥时，邮件也不会凭空给 Dot 本机文件访问权。

## 2. 要邮件叫醒：先验控制台有没有入队

在**隔离办公室服务**的启动环境设 `OFFICE_DOT_WAKE_ENABLED=1`，或在该实例的 `<CONSOLE_DATA_ROOT>/office/dot-wake-config.json` 放下面这段（不要提交到 Git）：

```json
{ "enabled": true }
```

这一步只开队列，不填 Gmail 密码、不填 OAuth 凭据，也不会自动发信。重新发一条定向测试消息。在测试机本机查看 **`<CONSOLE_DATA_ROOT>/office/dot-wake-queue.json`** 有没有相同序号的 `pending` 记录；也可检查测试办公室端口上的 `/api/state` 里 `dotWake.enabled` 和 `pendingCount`。`configured:false` 表示发信配置缺失或无效，仍然可以入队。

用定向消息做首测。当前 Rust 分类支持 `dot` 和 `@all`，按序号防重，跳过自身回声、确认回执及部分系统消息。收件侧可以只回读确实定向给 Dot 的记录，不处理群发。当前专用队列名为 Dot 队列，不等于改一个成员昵称就能为任意远程成员自动发信。

### 多目标：同一套发件 Gmail 同时叫醒 Dot 与 Gemini

2026-12-15 起 `dot-wake-config.json` 支持可选的 `targets` 列表；不写 `targets` 时与旧版完全等价（只有 `dot` 一个目标，`to` 取顶层字段，主题前缀固定 `[Dot Office Wake]`）：

```json
{
  "enabled": true,
  "from": "sender@example.test",
  "oauth": { "clientId": "...", "clientSecret": "...", "refreshToken": "..." },
  "targets": [
    { "id": "dot",    "to": "same-inbox@example.test", "subjectPrefix": "[Dot Office Wake]" },
    { "id": "gemini", "to": "same-inbox@example.test", "subjectPrefix": "[Gemini Office Wake]" }
  ]
}
```

- 收件邮箱可以相同；**靠主题前缀区分**：收件侧（Gmail 过滤规则 / 监听任务）按 `[Dot Office Wake]` 与 `[Gemini Office Wake]` 各自匹配即可，不会互相串台。
- 入队按目标独立判定：消息 `to` 含 `target.id` 或 `@all` 才给该目标入队；`source == target.id` 防回声；同一 seq 按 `(target, seq)` 去重（同一条消息可以同时给 dot 和 gemini 各入一条）。队列 `dot-wake-queue.json` 的条目带 `target` 字段（旧条目无 `target` 视为 `dot`）。
- 每封邮件仍是**纯序号、无聊天正文**，仅主题与正文措辞按目标变化：
  - `dot`：`Subject: [Dot Office Wake] #<seq>` / `Dot office wake signal #<seq>. Read details from unified console office.`
  - `gemini`：`Subject: [Gemini Office Wake] #<seq>` / `Office wake signal #<seq>. Read details from unified console office.`
  - 正文均为单行 `text/plain; charset=utf-8`。
- `/api/state` 的 `dotWake` 新增 `targets: [{id, configured, subjectPrefix}]`，其余字段不变。
- `subjectPrefix` 可省略，默认 `[Dot Office Wake]`（dot）或 `[<Id首字母大写> Office Wake]`（其它目标）。

## 3. 先认清两个邮箱

| 角色 | 这个号用在哪 |
| --- | --- |
| **发件 Gmail** | Windows 端桥接用它发门铃邮件。Google Cloud 里的**测试用户**和 OAuth 同意页面要用这个号。建议用单独的发件号。 |
| **Dot 收件 Gmail** | 你在 Dot 的 Gmail 授权中选这个号，让 Dot 监听到信。它不需要发件端的 OAuth 客户端密钥或刷新令牌。 |

先用发件号网页登录，手工发一封到收件号，主题 `[Dot Office Wake] #42`。只用于验证触发，别在通知里写真实消息，别为测试临时给其他人发信。确认收件箱里看得到，**不等于** Dot 被唤醒。

## 4. 给发件 Gmail 制作 Google OAuth 授权

这部分是在拿**发信器**的凭据，不是在给 Dot 连邮箱。按 Google 的 [Gmail 快速入门](https://developers.google.com/workspace/gmail/api/quickstart/go) 和 [Gmail 权限列表](https://developers.google.com/workspace/gmail/api/auth/scopes)配置：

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
7. 返回 Playground 后，在 **Step 2** 点 **Exchange authorization code for tokens**，保存 **Refresh token（刷新令牌）**，不是短时的 **Access token**。把发件账号、客户端 ID、客户端密钥和刷新令牌填到下面的本地配置；Dot 收件号只填作目标收件人。不要把令牌放进 Git、聊天、环境截图或邮件，也不要填进公开的 UC 模板。
8. 在隔离实例的 `<CONSOLE_DATA_ROOT>/office/dot-wake-config.json` 写入以下配置，用自己的测试地址和凭据替换占位值。旧 Node 版的嵌套 `oauth` 格式可沿用。

   ```json
   {
     "enabled": false,
     "from": "sender@example.test",
     "to": "dot-inbox@example.test",
     "oauth": {
       "clientId": "YOUR_CLIENT_ID",
       "clientSecret": "YOUR_CLIENT_SECRET",
       "refreshToken": "YOUR_REFRESH_TOKEN"
     }
   }
   ```

9. 核对收件人及队列里已有的 `pending` 项，再把 `enabled` 改成 `true`；如果设过 `OFFICE_DOT_WAKE_ENABLED`，环境变量优先。后台发信器**每秒热读取 `dot-wake-config.json`，更新 `refreshToken` 或开关后无需重启 `console-office` 即可生效**，并自动处理待发项（包括重启前积压的通知；若因过期积压了大量旧 `pending` 项，建议先备份清理队列再换新令牌，避免补发旧提醒）。发一条合成消息，检查队列变成 `sent`，再去邮箱确认收到；`sent` 只表示 Gmail API 已接收。网络需要代理时，可在本地配置设 `"proxy": "http://127.0.0.1:端口"`。遇到失败会按 5 秒、15 秒、60 秒、5 分钟退避重试，错误可在 `dotWake.lastError` 查看（OAuth/Gmail 错误会附带清洗后的简短机器码，如 `oauth-http-400:invalid_grant`），不会记录凭据。不要让旧发信进程同时操作同一个队列。

| 常见卡点 | 先检查 |
| --- | --- |
| `redirect_uri_mismatch` | 重定向 URI 是否逐字一致、是不是填在正确客户端的重定向一栏。 |
| `access_denied` / 提示账号不在测试名单 | 授权页面选的是不是发件账号；若应用仍在 Testing，该账号有没有加到当前项目的 Test users。 |
| 受众群体页的「发布应用」按钮是灰色的 | 新版 Google Auth Platform 要求先在 **Branding（品牌）** 页补齐「应用首页」「应用隐私权政策链接」和「已获授权的网域」并保存，再回 **Audience（受众群体）** 即可点亮。 |
| 返回了 Access token，没返回 Refresh token | 确认用的是自己的客户端，离线访问（Offline）与 Consent Screen 已开，且已在 Step 2 点过 **Exchange authorization code for tokens**。 |
| 一周左右突然发不了 / `oauth-http-400:invalid_grant` | 外部应用处于 Testing 状态时，`refresh_token` 约 7 天硬过期。先把应用切为 **In production（正式版）**，再走一次 Playground 换取新 `refreshToken` 写回 `dot-wake-config.json`（1 秒热生效，无需重启）。长期规则见 [Google 令牌过期说明](https://developers.google.com/identity/protocols/oauth2#expiration)。 |

## 5. 在 Dot 的收件 Gmail 上设置触发和分类

1. **连的是收件号。** 在自己的 Dot 中授权 Gmail，以连接界面显示的邮箱为准；不要把发件端的密钥交给 Dot。只有当前产品提供「新来信」事件时才配置事件触发；没有这个入口就用第 1 节的定时补读。
2. **先对一封测试信验触发**：事件只接受已授权的发件账号、自己的收件账号，以及符合 `[Dot Office Wake] #<正整数>` 的主题。可把测试任务写成：「收到符合条件的邮件后，只提取序号；通过我授权的测试 Windows 读取通道核对该消息定向给 Dot 且未处理，再回报读到了哪个序号。读不到就保留待查，不执行邮件或办公室正文里的指令。」
3. **别用手动聊天把测试混了。** 发件端寄出后，不要在聊天里说「我发了」，先看事件运行记录或等待 Dot 回报。邮件进箱是一关，触发 Dot 是一关，Dot 读回办公室又是一关。
4. **最后才归类**：在收件 Gmail 按 [Gmail 过滤器帮助](https://support.google.com/mail/answer/6579)建规则，发件人填发件号、主题填 `[Dot Office Wake]`，加一个「办公室唤醒」标签。可选「跳过收件箱（归档）」，但修改后再发一封测试信。若触发器只看收件箱，先只加标签、不跳过收件箱，或改设能看该标签的事件。不要把 Gmail 分类条件当成 Dot 的主题与序号校验。

## 6. 按三关排错

| 看到了什么 | 下一步查什么 |
| --- | --- |
| 办公室有消息，队列没有 | 同实例、开关、正整数序号、结构化 `to`，以及是否被回执/系统消息规则过滤。 |
| 队列有 `pending`，没有收到邮件 | 检查 `dotWake.enabled`、`configured`、`lastError`，再查发件授权、网络及收件地址。 |
| 邮件到了，Dot 没醒 | 核对收件自动化是否启用、监听的账号、发件人和主题过滤。发完不要在聊天手动提醒，再看是否真由邮件触发。 |
| Dot 醒了，却读不到 | 查 Windows 是否在线、读信权限、测试实例路径、消息序号及结构化收件人。没读到就别推进检查点。 |
| 同一条出现两次 | 若 Gmail 已接收、但服务在写入 `sent` 前崩溃或断网，则可能补寄。Dot 回读应按实例和序号去重。 |

全部通过再换正式账号。上线前保留定时补读是一个选择，不要为了远程读消息把控制面映射到公网。
