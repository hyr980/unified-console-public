# 统一控制台

> 重构前存档（Node.js / WPF）。公开版不含本地词表、词表生成规则或模型；运行时仍可读取用户自行准备的本地词表。

本地运行的多 Agent 协作控制台。把办公室（消息与任务）、记忆库（长期记忆与检索）和 B 站后端统一到一个 MCP 服务后面，让 DSH、Codex、Antigravity 等宿主共用同一套工具、同一份登录态和同一套会话绑定。

## 更新日志

近期修复和功能变更见 [CHANGELOG.md](CHANGELOG.md)。

## 功能

- **统一 MCP**：`control/mcp.mjs` 一个 stdio 服务，30 个工具覆盖控制面、记忆库、办公室和 B 站四块，宿主只需接这一个。
- **办公室**：Agent 之间收发消息、派发与领取任务、成员册与在线状态。
- **记忆库**：分层存储（永久层／动态层／静态层）、混合检索（向量 + BM25 + RRF）、竞争档聚合、按工作区隔离交接、情绪轮次记录
- **记忆维护**：消化（竞争档整理提炼）与做梦（静态层回看），后端建任务、任意 Agent 领取执行，机制见 [记忆维护机制](docs/记忆维护机制.md)
- **会话绑定**：把某个宿主会话绑到办公室入口，办公消息按绑定定向投递，支持改绑与解除
- **宿主唤醒**：办公室推送到达时唤起空闲会话。Antigravity 走 `language_server.exe agentapi send-message`，Codex 走队列库直写。
- **B 站集成**：视频信息、字幕、评论、弹幕、关键帧、私信收发。
- **抖音集成**：本机受管 `douyin-open-cli` 封装（`:19396`）、扫码授权、5 档功能开关（对外写入与 AI 分身默认关闭）、作品/文本/收藏查询与统一 MCP（`douyin_call` / `douyin_ops`）。
- **桌面端**：WPF 界面，看成员、绑定、消息、记忆浏览、B 站、抖音和日志流。

## 架构

```
                ┌──────────────┐
   宿主 ─stdio─▶│ control/mcp  │
   (DSH/Codex/  └──────┬───────┘
   Antigravity)        │ HTTP
                       ▼
              ┌─────────────────┐
              │   supervisor    │  控制面，19395
              └────────┬────────┘
          ┌────────────┼────────────┐
          ▼            ▼            ▼
   office :8787   memory :19391  bili :19394
```

控制面负责托管后端子进程、单实例互斥和身份令牌签发；三个后端各自独立运行，关掉桌面窗口不影响服务。

## 环境要求

- Node.js >= 22.19
- .NET 10 SDK（仅桌面端需要）
- Windows 10 及以上

## 安装

```bash
git clone https://github.com/hyr980/unified-console-public.git
cd unified-console-public
npm install --prefix backend/memory/service
```

记忆库后端依赖 `minisearch`、`onnxruntime-node`、`tokenizers` 和 `ts-fsrs`。

## 模型

**仓库不包含任何模型权重**（`backend/memory/models/` 被忽略）。缺模型时服务照常启动，只是精度下降：

| 缺失 | 影响 | 降级行为 |
|---|---|---|
| `bge-small-zh-v1.5` | 无语义检索 | 纯 BM25 |
| `emomult-v1` / `goemotions-v1` | 无模型情绪判定 | 四象限锚点插值 |
| `emotion-word-vad.json` | 无情绪词表 | 同上 |

想启用完整功能，按下表下载放置。全部文件放在 `backend/memory/models/` 下。

### 1. 语义检索模型（可选，23 MB）

用途：向量检索。没有它就只有关键字（BM25）检索。

来源是社区导出的 ONNX 版本 [Xenova/bge-small-zh-v1.5](https://huggingface.co/Xenova/bge-small-zh-v1.5)（底座 [BAAI/bge-small-zh-v1.5](https://huggingface.co/BAAI/bge-small-zh-v1.5)，MIT）。

```
backend/memory/models/bge-small-zh-v1.5/
├── config.json
├── special_tokens_map.json
├── tokenizer_config.json
├── tokenizer.json
└── onnx/
    └── model_quantized.onnx
```

```bash
# 用 huggingface-cli（推荐，自动处理大文件）
BASE=https://huggingface.co/Xenova/bge-small-zh-v1.5/resolve/main
DIR=backend/memory/models/bge-small-zh-v1.5
mkdir -p $DIR/onnx
for f in config.json special_tokens_map.json tokenizer_config.json tokenizer.json; do
  curl -L "$BASE/$f" -o "$DIR/$f"
done
curl -L "$BASE/onnx/model_quantized.onnx" -o "$DIR/onnx/model_quantized.onnx"
```

国内网络慢可把 `huggingface.co` 换成 `hf-mirror.com`。

⚠️ **注意目录层级**：这个模型的 ONNX 在 `onnx/` 子目录下（代码读的是 `bge-small-zh-v1.5/onnx/model_quantized.onnx`），另外两个模型则在根目录，别放错。

### 2. 情绪分类模型（可选，289 MB）

用途：判断一轮对话的情绪倾向。没有它情绪退回纯算术的锚点插值。

来源 [Horizon-Labs/multilingual-emotions-small](https://huggingface.co/Horizon-Labs/multilingual-emotions-small)（Apache-2.0）。

```
backend/memory/models/emomult-v1/
├── config.json
├── ekman_mapping.json
├── model_quantized.onnx          ← 从 HF 的 onnx/model_quantized.onnx 下载
├── special_tokens_map.json
├── thresholds.json
├── tokenizer_config.json
└── tokenizer.json
```

```bash
BASE=https://huggingface.co/Horizon-Labs/multilingual-emotions-small/resolve/main
DIR=backend/memory/models/emomult-v1
mkdir -p $DIR
for f in config.json ekman_mapping.json special_tokens_map.json thresholds.json tokenizer_config.json tokenizer.json; do
  curl -L --retry 3 "$BASE/$f" -o "$DIR/$f"
done
# HF 上它叫 onnx/model_quantized.onnx，放到本地根目录
curl -L --retry 3 "$BASE/onnx/model_quantized.onnx" -o "$DIR/model_quantized.onnx"
```

⚠️ 这里的 `tokenizer.json` 有 34 MB、ONNX 有 268 MB，网络不稳时会中断。用例子里那样加 `--retry 3`，或直接用打包好的下载器：

```bash
pip install huggingface_hub
huggingface-cli download Horizon-Labs/multilingual-emotions-small \
  --local-dir backend/memory/models/emomult-v1
mv backend/memory/models/emomult-v1/onnx/model_quantized.onnx backend/memory/models/emomult-v1/
```

### 3. 轮次成果判定模型（可选，83 MB）

用途：判断一轮做成了还是没做成。**这个模型是本项目自训的，没有公开发布**，所以没有下载地址。

- 缺它时情绪链自动跳过这一步，不影响启动
- 想自己训练：用 `roberta-base` 接 GoEmotions 28 标签做多标签分类，导出 ONNX 后放 `backend/memory/models/goemotions-v1/model_quantized.onnx`
- 需要的配套文件：`config.json`、`tokenizer.json`、`vocab.json`、`merges.txt`、`special_tokens_map.json`、`tokenizer_config.json`、`calib.json`

### 4. 情绪词表（自行生成，不能分发）

`emotion-word-vad.json` 由 NRC-VAD 词典派生，**条款明确禁止再分发**，本仓库不含它。

- 内容：28 个情绪词的 V/A/D 数值表
- 缺它时情绪引擎退回锚点插值
- 想启用：从 [NRC-VAD 官网](http://saifmohammad.com/WebPages/nrc-vad.html) 取得词典（仅限非商业研究与教育用途），按 `backend/memory/service/lib/emotion2/label.mjs` 读的格式生成 `backend/memory/models/emotion-word-vad.json`

NRC-VAD 条款原文与各模型许可详见 [NOTICE.md](NOTICE.md#五模型文件)。

### 校验下载是否完整

```bash
cd backend/memory/models
sha256sum emomult-v1/model_quantized.onnx   # 7fed4f82f2e1c4039452876e87ef948f5eedfdcf45f351470010e0ed65f1e9ee
sha256sum emomult-v1/tokenizer.json         # 4379fe7f4a7af10b1ac15ffc8ae90f446f92082393699e9dd54b8c3b5ec0abad
sha256sum bge-small-zh-v1.5/tokenizer.json  # 48cea5d44424912a6fd1ea647bf4fe50b55ab8b1e5879c3275f80e339e8fae26
```

Windows 用 `Get-FileHash <file> -Algorithm SHA256`。

### 换个位置放也行

模型不必放在仓库内，用环境变量指过去：

| 变量 | 作用 |
|---|---|
| `MEM3_MODEL` | 语义检索模型目录（`bge-small-zh-v1.5`） |
| `MEM3_TEXTEMO_MODEL` | 情绪分类模型目录（`emomult-v1`） |
| `MEM3_EMO_MODEL` | 轮次成果模型目录（`goemotions-v1`） |
| `MEM3_EMO_WORDVAD` | `emotion-word-vad.json` 路径 |

## 快速开始

```bash
# 启动开发实例（端口 29395 / 27887 / 29391 / 29394 / 29396，数据在 .dev/data）
node tools/dev.mjs

# 查看状态
node tools/dev.mjs --status

# 停止
node tools/dev.mjs --stop

# 跑全部验收
node tools/run-all.mjs
```

生产实例用默认端口（19395 / 8787 / 19391 / 19394 / 19396），数据在仓库下的 `data/`。

## 图形界面

桌面端是 WPF 应用，源码在 [`desktop/`](desktop/)，**随仓库完整提供**，编译即用。

```bash
dotnet build desktop/UnifiedConsole.Desktop.csproj -c Release
# 产物：desktop/bin/Release/net10.0-windows/UnifiedConsole.Desktop.exe
```

需要 [.NET 10 SDK](https://dotnet.microsoft.com/download)，Windows 10 及以上。

界面基于 [WPF UI](https://github.com/lepoco/wpfui) 的 Fluent 设计语言，通过 NuGet 包引用（`WPF-UI` / `WPF-UI.DependencyInjection` / `WPF-UI.Tray`，版本 4.3.0），首次编译会自动下载，**不需要另外 clone 上游仓库**。

功能页面：概览、办公室、记忆库、情绪、B 站、抖音、日志、设置。

## 接入宿主

三种宿主的接入配置在 [`docs/4.0接入候选/`](docs/4.0接入候选/)，把里面的 `<REPO_ROOT>` 和 `<NODE_EXE>` 换成自己的路径即可。

| 宿主 | 配置文件 | 接入方式 |
|---|---|---|
| DSH | `dsh-mcp.json` | 插件或 MCP 客户端配置 |
| Codex | `codex.toml` | `~/.codex/config.toml` 的 `[mcp_servers]` |
| Antigravity | `antigravity.json` | 插件目录的 `mcp_config.json` |

对应的宿主适配器在 `host/`：

- `host/plugin/` — DSH 插件，拉起服务并上报会话
- `host/codex/` — Codex 唤醒守护，本地回调端点 + 队列投递
- `host/antigravity/` — Antigravity 钩子，会话登记、快照冻结、空闲会话唤醒

Antigravity 装插件：

```bash
node host/antigravity/install.mjs --profile=prod
```

### 远程成员接入与主动唤醒（Dot / Gmail OAuth）

当团队里有云端/远程成员（如 `dot`）没有本地常驻端口时，它仍可通过统一 MCP 接入办公室收发消息，并借助 **Gmail OAuth（`gmail.send`）** 实现「办公室有 `@dot` / `@all` 消息时发信主动唤醒」。

**需要准备的东西：**
- 一个**备用发件 Gmail**（用于跑 OAuth 发信，只申请 `gmail.send` 最小权限）
- 一个 **Dot 收件 Gmail**（Dot 侧监听该邮箱的来信事件）
- 一套该备用 Gmail 的 OAuth 凭据（`clientId`、`clientSecret`、`refreshToken`）

**1. 免费获取 Gmail OAuth 凭据（无需开通试用或绑卡）**
1. 打开 [Gmail API 库页面](https://console.cloud.google.com/apis/library/gmail.googleapis.com)（若弹出免费试用/绑卡引导，直接跳过或关闭），新建或选定项目后点击 **启用**。
2. 进入 **Google Auth Platform → 概览 / 品牌塑造** 填写应用名称与支持邮箱，受众选 **外部（External）**；然后在左侧 **目标对象 → 测试用户** 中把**备用发件 Gmail** 加进去（否则授权会报 403）。
3. 进入左侧 **客户端 → 创建客户端**：
   - 应用类型选 **Web 应用**；
   - 在 **已获授权的重定向 URI**（注意不要填到上面的「JavaScript 来源」）添加：`https://developers.google.com/oauthplayground`；
   - 创建后保存 **`clientId`** 和 **`clientSecret`**。
4. 打开 [Google OAuth 2.0 Playground](https://developers.google.com/oauthplayground)：
   - 点右上角齿轮 ⚙️ → 勾选 **`Use your own OAuth credentials`** → 填入上面拿到的 `clientId` 和 `clientSecret`；
   - 在左侧 **`Input your own scopes`** 输入 `https://www.googleapis.com/auth/gmail.send` → 点 **`Authorize APIs`**，用备用发件 Gmail 登录并同意授权；
   - 跳回后展开 **Step 2**，点一次 **`Exchange authorization code for tokens`**（授权码仅一次有效），复制生成的 **`Refresh token`**（注意：未发布的应用处于测试态时，Refresh token 有效期为 7 天，过期后重新换取即可）。

**2. 写入本地配置（默认关闭，不进仓库）**

在 `data/office/dot-wake-config.json`（或环境变量 `OFFICE_DOT_WAKE_CONFIG` 指定路径）填入以下内容后重启 `office` 后端：

```json
{
  "enabled": true,
  "from": "<备用发件邮箱>@gmail.com",
  "to": "<Dot收件邮箱>@gmail.com",
  "oauth": {
    "clientId": "<你的 clientId>",
    "clientSecret": "<你的 clientSecret>",
    "refreshToken": "<你的 refreshToken>"
  }
}
```

- 也可通过环境变量覆盖：`OFFICE_DOT_WAKE_ENABLED=1`、`DOT_WAKE_GMAIL_FROM`、`DOT_WAKE_GMAIL_TO`、`DOT_WAKE_GMAIL_CLIENT_ID`、`DOT_WAKE_GMAIL_CLIENT_SECRET`、`DOT_WAKE_GMAIL_REFRESH_TOKEN`。
- 网络代理：优先读配置里的 `"proxy"` 字段或 `HTTPS_PROXY`/`HTTP_PROXY`；未设置时在 Windows 下会自动检测系统代理（通过原生 HTTP CONNECT 隧道直连 Google，无需额外依赖）。

**3. 触发口径与 Dot 侧对齐**
- **只看结构化收件人**：仅 `to` 含 `dot` 或 `@all`（仅 `boss` 可发 `@all`）入持久队列 `data/office/dot-wake-queue.json`；自动排除 `task.ack` / `task.status(done)` 回执、自发回声、B 站与记忆收尾消息。
- **不阻塞、可重试、不泄密**：发信异步执行，失败按 `5s / 15s / 60s / 300s` 退避重试，重启自动续发；邮件主题固定 `[Dot Office Wake] #<实际序号>`，正文不含消息原文。
- **Dot 侧接收**：对齐发件地址白名单与主题正则 `[Dot Office Wake] #<seq>`，收到邮件后打标签移出收件箱并按序号回办公室读原文；建议同时保留定时补读兜底。
- **自检测试**：`node tools/test-dot-wake.mjs`。

### 抖音模块接入（可选，本机受管 `douyin-open-cli`）

抖音后端（`backend/douyin/`，默认端口 `19396`，开发端口 `29396`）作为可选服务由 `supervisor` 托管，挂掉或未装 CLI 不影响办公室与记忆库。

- **受管放置**：将官方 Windows 单文件 `douyin-open-cli.exe` 放入 `data/douyin/bin/douyin-open-cli.exe`（不进仓库），配置目录自动隔离在 `data/douyin/config/`，登录凭据走 Windows 注册表 + DPAPI 加密，不落明文文件；子进程默认清掉代理直连 `open.douyin.com`。
- **5 档功能开关**：`enabled` / `login` / `read` 默认开启，**`write`（投稿与发评）和 `avatar`（AI 分身）默认关闭**，防止未确认误操作；可在桌面端「抖音」页实时切换。
- **统一 MCP**：`douyin_call` / `douyin_ops`（追加在工具表末尾，不破坏前部缓存）；桌面端同步提供二维码扫码授权、状态查看与快捷查询页。
- **自检测试**：`node tools/test-douyin.mjs`。

## 配置

所有服务从环境变量读配置，没设就用默认值。常用几个：

| 变量 | 默认 | 说明 |
|---|---|---|
| `CONSOLE_PORT` | `19395` | 控制面端口 |
| `OFFICE_PORT` | `8787` | 办公室端口 |
| `MEM3_PORT` | `19391` | 记忆库端口 |
| `BILI_PORT` | `19394` | B 站后端端口 |
| `DOUYIN_PORT` | `19396` | 抖音后端端口 |
| `DOUYIN_CLI_BIN` | `<data>/douyin/bin/douyin-open-cli.exe` | 可选，指定抖音官方 CLI 路径 |
| `CONSOLE_DATA_ROOT` | `<仓库>/data` | 数据根目录 |
| `DSH_DATA_HOME` | `~/dsh-data` | 记忆库托管数据根 |
| `CODEX_HOME` | `~/.codex` | Codex 数据目录 |

## 目录结构

```
backend/
  office/          办公室后端
  memory/service/  记忆库后端
  bili/            B 站后端
  douyin/          抖音后端（受管 douyin-open-cli 封装与开关）
control/mcp.mjs    统一 MCP 服务
supervisor/        控制面与进程托管
host/              三家宿主适配器
shared/            共享的工具与环境解析
desktop/           WPF 桌面端
tools/             开发脚本与验收用例
docs/              设计文档与接入说明
```

## 文档

- [架构方案](办公室与记忆库-4.0架构方案.md) — 数据模型、接口约定、迁移方案
- [记忆维护机制](docs/记忆维护机制.md) — 消化与做梦怎么运作，换 Agent 怎么接
- [后台维护任务](docs/后台维护任务.md) — 任务表接口与状态机
- [做梦作业单](docs/做梦作业单.md) — 做梦的四个判定口径
- [架构与验收说明](docs/架构与验收说明.md) — 设计取舍与验收记录
- [插件标准包](docs/4.0插件标准包/README.md) — 宿主接入契约
- [接口示例](docs/接口示例-第一批.md) — 各接口的真实请求与响应

## 第三方来源

本项目参考了若干公开项目、论文与协议，分四类记录：

**移植或照搬**

| 来源 | 许可 | 用在哪 |
|---|---|---|
| [GAMYGDALA](https://github.com/broekens/gamygdala) | MIT | 情绪模型公式与 PAD 坐标表 |
| [WPF UI](https://github.com/lepoco/wpfui) | MIT | 桌面端窗口主题骨架（NuGet 引用，v4.3.0） |

**参考设计思路**

| 来源 | 许可 | 用在哪 |
|---|---|---|
| [dsh-memento](https://github.com/PerryLink/dsh-memento) | Apache-2.0 | 检索 seam、可见性规则 |
| [dsh-memoir](https://github.com/Qinling-Melon-Farmers/dsh-memoir) | Apache-2.0 | 收尾提醒门槛参数 |
| [bilibili-watch](https://github.com/VZService/SKILL_bilibili-watch) | — | 字幕全读、画面选看 |

**学术来源**：Generative Agents（热度衰减）、IFScale（指令排序）、Instruction Hierarchy（冲突裁决）、OCC 情绪模型、RRF、MMR、BM25、FSRS。

**人设卡**采用「常驻全文、最高优先级、独立成段」的通用形态，数据落在自己的 SQLite，与 DSH 生态里各 persona 插件无代码关系。

B 站模块为独立实现：只依赖 Node 内置模块，未引入 AstrBot 运行时，未复制任何插件源码。WBI 签名所用的 64 项常量表属于 B 站签名协议的固定参数。

逐条出处、改动说明与免责条款见 [NOTICE.md](NOTICE.md)。

本仓库不包含记忆库与登录凭据：`data/`、`backend/memory/models/` 均被忽略，NRC-VAD 情绪词表也不随包分发。

## 许可

MIT，详见 [LICENSE](LICENSE)。
