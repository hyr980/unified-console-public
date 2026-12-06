# 第三方来源与致谢

本项目在实现过程中参考了若干公开项目、论文与协议。按「参考的是什么」分为四类：

- **一、移植或照搬** — 直接使用其代码或算法实现
- **二、参考设计思路** — 采纳结构、规则或参数，代码独立实现
- **三、学术与算法来源** — 引用公式与结论
- **四、协议与数据** — 使用公开协议参数或第三方数据集

---

## 一、移植或照搬的

### GAMYGDALA 情绪模型

`backend/memory/service/lib/emotion.mjs` 的公式、情绪分档和 PAD 坐标表来自 GAMYGDALA（2026-10-31 通读其 `js/Gamygdala.js` 后移植）。

- 项目：https://github.com/broekens/gamygdala
- 作者：Joost Broekens，TU Delft
- 许可：MIT
- 改动三处：衰减尺度由秒级改为小时级、目标清单换成项目自己的、事件来源改为工具成败与任务结果。PAD 表与三个公式未改。

### WPF UI 桌面模板

桌面端的窗口、主题、导航骨架起自 WPF UI 的 Fluent 模板。

- **项目仓库**：https://github.com/lepoco/wpfui
- 作者：Leszek Pomianowski 与 WPF UI Contributors
- 官网：https://lepo.co/
- 许可：MIT（旧版 WPF 桌面端时期使用，4.0 已切换为 Tauri 2 + React 19，原 `desktop/LICENSE-WPFUI.txt` 随旧壳移出）
- **使用方式**：通过 NuGet 包引用，**未复制其源码**

引用的三个包（版本 4.3.0）：

| 包 | 用途 |
|---|---|
| [`WPF-UI`](https://www.nuget.org/packages/WPF-UI) | 窗口、主题、导航、控件 |
| [`WPF-UI.DependencyInjection`](https://www.nuget.org/packages/WPF-UI.DependencyInjection) | 依赖注入集成 |
| [`WPF-UI.Tray`](https://www.nuget.org/packages/WPF-UI.Tray) | 托盘图标 |

⚠️ 本项目早期用的是 4.2.0。该版本在 NuGet 上已被标记弃用（原因：`CriticalBugs`），现已升级到 4.3.0。**安装依赖时别回退到 4.2.0。**

#### 那个 `wpfui/` 目录是什么

仓库里**没有** `wpfui/` 目录，也不需要有。

开发时曾把上游源码 clone 到本地做模板参照（`lepoco/wpfui` 的 `4.3.0` 标签，commit `153baadeaf475875a81a4605881ca5c2dbe53972`），但它带自己的 `.git`，纳入本仓库会变成内嵌仓库；加上 33 MB 上游源码没有复制进历史的必要，所以被 `.gitignore` 排除。

**编译不依赖它**——所有依赖都走 NuGet。在新机器上 `dotnet build` 即可，不需要另外 clone 上游。

---

## 二、参考设计思路的

以下均为采纳结构与规则、代码独立实现，未复制源码。

### dsh-memento

`backend/memory/service/lib/protocol/retrieval.mjs` 与 `visibility.mjs` 参考了其架构。

- 项目：https://github.com/PerryLink/dsh-memento
- 作者：PerryLink
- 许可：Apache-2.0
- 参考两点：检索提供者的三角色 seam（Service Definition / Provider / Consumer）与优雅降级；可见性规则（`agentKey` 为空即共享层，否则按 `scope` 与 `workspaceKey` 过滤）

### dsh-memoir

`host/plugin/lib/reminder.js` 的自动收尾提醒门槛参考了其口径。

- 项目：https://github.com/Qinling-Melon-Farmers/dsh-memoir
- 作者：Qinling-Melon-Farmers
- 许可：Apache-2.0
- 参考三项默认值（`every` / `cooldownMin` / `minTools`）与两条去重规则
- **实现方式不同**：memoir 会插入消息让模型再跑一整回合；本项目只用纯规则判断、加一行提醒，不调模型

### DSH 宿主自带实现

`host/plugin/lib/bili-auto-handover.mjs` 判断上下文占比时，取数顺序参考 DSH 自带的会话实现。

- 出处：`dsh-client-ui-conversation/context-occupancy.ts`
- 规则：`projectedTokens ?? pressureTokens`，两者都没有则不判
- 属于 DSH 宿主内部实现，非独立开源项目

### bilibili-watch 与 B 站眼睛

`backend/bili/lib/api.mjs` 与 `per-agent.mjs` 的两处做法参考了它们。

- https://github.com/VZService/SKILL_bilibili-watch — 字幕全读、画面选看的思路
- Bilibili Eyes 系列 MCP — 日报标题行用 `### BV号` 的格式
- **未复制代码**：本项目自己调 B 站 playurl 接口取 DASH 流、用 ffmpeg 抽帧

### AstrBot 插件生态

`docs/AstrBot插件移植清单.md` 记录了从中筛选的能力范围，用于确定 B 站模块要覆盖什么。

- 插件市场：https://github.com/AstrBotDevs/AstrBot_Plugins_Collection
- 清单中逐个列了作者与仓库地址
- **B 站模块是独立实现**：只依赖 Node 内置模块与自己仓库内的文件，未引入 AstrBot 运行时，未复制任何插件源码

### 人设卡（Persona）

`backend/memory/service/lib/renderStore.mjs` 的 `personaBlock()` 从 `mem.db` 取 `pinned = 1` 或 `inject_kind = 'always'` 的条目，按 `track` 排序后**全文**渲染为 `## 我是谁` 段。

「人设卡」在 DSH 生态被多个插件使用过，例如 [dsh-soul-md](https://www.npmjs.com/package/dsh-soul-md)、[dsh-persona-cards](https://dshplugin.online/plugins/lyufeng000--dsh-persona-cards)、[dsh-persona-panel](https://dshplugin.online/plugins/mihomooo--dsh-persona-panel)，共同形态是「一张常驻的人物设定，全文注入，优先级最高」。

- 本项目为**独立设计**：数据落在自己的 SQLite（`items` 表），靠 `pinned` / `inject_kind` 两个字段标记，与上述插件无代码关系
- 参考的只有「常驻全文、最高优先级、独立成段」这一通用形态

---

## 三、学术与算法来源

引用公式与结论，不含代码。

| 来源 | 用在哪 | 具体 |
|---|---|---|
| [Generative Agents](https://arxiv.org/abs/2304.03442) — Park et al. 2023 | 记忆热度衰减 | `recency = 0.995^小时` 的指数衰减形式 |
| [IFScale](https://arxiv.org/abs/2507.11538) | 永久层排序 | 长指令列表有前段偏置 ⇒ 按 `prio` 降序排 |
| [Instruction Hierarchy](https://arxiv.org/abs/2404.13208) | 冲突裁决提示 | 模型不天然区分优先级 ⇒ 显式写明「红线 > 做事 > 思考 > 偏好」 |
| Ebbinghaus 遗忘曲线 | 衰减模型备选 | `S(t)=S₀·e^(−λt)`，半衰期按领域取 1~30 天 |
| OCC 情绪模型 — Ortony, Clore, Collins (1988) | 情绪分类 | 组合规则与中文译名 |
| RRF（倒数排名融合） | 混合检索融合 | `score = Σ 1/(k + rank_i)`，k=60 取论文推荐值 |
| MMR（最大边际相关） | 结果去冗余 | `λ·sim(q,d) − (1−λ)·max sim(d, 已选)`，λ=0.7 |
| [BM25](https://en.wikipedia.org/wiki/Okapi_BM25) | 全文检索 | 经 `minisearch` 实现 |
| [FSRS](https://github.com/open-spaced-repetition/ts-fsrs) | 间隔重复调度 | 经 `ts-fsrs` 实现 |

---

## 四、协议与数据

### B 站 WBI 签名

`backend/bili/lib/api.mjs` 的 `MIXIN_KEY_ENC_TAB` 是 64 项重排表，属于 B 站前端脚本中的固定常量。

- 无官方文档，公开资料见 https://github.com/SocialSisterYi/bilibili-API-collect
- 该表是签名协议的一部分，任何实现都必须使用同一组值，不构成对某个项目的代码引用
- 签名逻辑（取 key、按表重排、截取 32 位、排序拼接、MD5）为本项目重写

### NRC-VAD 情绪词表

`backend/memory/models/emotion-word-vad.json` 由 NRC-VAD 词典转换生成（28 个 GoEmotions 标签的 VAD 分值），**不随本仓库分发**。

- 版权：National Research Council Canada，作者 Saif M. Mohammad
- 条款要点（`README.txt` §IX）：
  - 仅限**非商业研究**与教育用途
  - 引用相关论文
  - **禁止再分发**（No Redistribution），不得转租或授权第三方使用
  - 保留 NRC 的版权声明
- 需要时请自行从 http://saifmohammad.com/WebPages/nrc-vad.html 获取，放到 `backend/memory/models/nrc-vad/` 后生成上表
- 缺该文件时情绪引擎自动走锚点插值兜底，不影响运行

---

## 五、模型文件

**本项目不随包分发任何模型权重。** 当前的 `local/models/` 随整个 `local/` 被 Git 忽略；旧版模型路径仅作历史记录。发布规则见 [分发清单](docs/distribution.md)。

### 为什么一个都不打包

三个原因，任一条都足以排除：

1. **体积**：合计约 408 MB，超过 GitHub 单文件与仓库的合理范围（单文件 >100 MB 会被直接拒收）
2. **许可不一致**：四个模型分属 MIT、Apache-2.0、NRC 自定义条款、以及一个来路不明的
3. **有一个明确禁止再分发**：NRC-VAD，见下方原文

### 逐个说明

| 模型 | 大小 | 用途 | 来源 | 许可 | 能否分发 |
|---|---|---|---|---|---|
| `bge-small-zh-v1.5` | 23 MB | 语义检索嵌入 | [BAAI](https://huggingface.co/BAAI/bge-small-zh-v1.5) | **MIT（表中链接的底座）** | 不打包；实际 ONNX 文件与配套文件另核 |
| `emomult-v1` | 289 MB | 中文 28 类情绪分类 | [Horizon-Labs/multilingual-emotions-small](https://huggingface.co/Horizon-Labs/multilingual-emotions-small) | **Apache-2.0（上游声明）** | 不打包；按实际版本与文件复核 |
| `goemotions-v1` | 83 MB | 轮次成果判定 | 本项目自训（RoBERTa 架构，`config.json` 显示 6 层 / 768 隐藏 / 词表 50265，与 `roberta-base` 同形） | **未知** | ❌ 来路不清 |
| `nrc-vad` | 13 MB | 情感词表 | [NRC-VAD v2.1](http://saifmohammad.com/WebPages/nrc-vad.html) | NRC 自定义 | ❌ **禁止再分发** |
| `emotion-word-vad.json` | 4 KB | 由 NRC-VAD 派生的 28 词表 | 同上 | 同上 | ❌ **禁止再分发** |

### 两个明确不能放的

**NRC-VAD 词表**——条款第 IX 节第 5 条原文：

> **5. No Redistribution:** Do not redistribute the data. Direct interested parties to the
> lexicon home page. You may not rent or license the use of the lexicon nor otherwise
> permit third parties to use it.

同时第 1 条限定为「非商业研究」与教育用途。⇒ 不能发，也不能改个名字发。

**`emotion-word-vad.json`**——它只有 4 KB，是 28 个情绪词的 V/A/D 数值，看着像自己写的；但那些数值直接取自 NRC-VAD，属于**派生数据**，本项目按保守规则一并禁止打包或上传。

**`goemotions-v1`**——目录里没有任何 LICENSE/NOTICE 文件，模型清单也没写清底座与训练数据的确切来源。`config.json` 显示的架构与 `roberta-base` 同形，但**这只是推断、未经证实**（底座是否真是 `roberta-base`、训练数据是哪个 GoEmotions 版本，都没有记录可查）。在自己能拿出完整来源链之前，按不可分发处理。

当前 Rust 可选读取本机模型目录中的 `emotion-word-vad.json`。项目不提供该文件，不把其内容编译进程序，也不随包分发；缺文件或格式无效时只使用原有任务信号。旧提交与旧构建仍需按其实际内容核查。

### 缺模型时的行为

全部模型均为**可选依赖**，缺了服务照常启动：

| 缺失 | 影响 | 降级行为 |
|---|---|---|
| `bge-small-zh-v1.5` | 无语义检索 | 纯 BM25 |
| `emomult-v1` / `goemotions-v1` | 无模型情绪判定 | 四象限锚点插值 |
| `emotion-word-vad.json` | 无情绪词表 | 同上 |

精度下降，功能不中断。

### 需要完整功能时

按 [模型指南](docs/models.md) 自行获取并放置。旧版路径 `backend/memory/models/模型清单.md` 已随 4.0 移出，可从上方 HF 链接重建目录结构。

---

## 六、依赖包

| 包 | 版本 | 用途 | 许可 |
|---|---|---|---|
| `minisearch` | 7.2.0 | 全文检索 | MIT |
| `onnxruntime-node` | 1.31.1 | 本地模型推理 | MIT |
| `tokenizers` | ^0.23.2 | 分词 | Apache-2.0 |
| `ts-fsrs` | 6.0.0 | 间隔重复调度 | MIT |
| `WPF-UI` | 4.2.0 | 桌面端界面组件 | MIT |
| `CommunityToolkit.Mvvm` | 8.4.0 | 桌面端 MVVM | MIT |
| `Microsoft.Extensions.Hosting` | 10.0.1 | 桌面端依赖注入 | MIT |

---

## 免责

本项目按 GNU GPLv3 许可「原样」提供，不附带任何明示或暗示的担保。

- B 站相关代码依赖其网页接口的现行行为，接口调整后可能失效。使用前请自行确认符合《哔哩哔哩用户协议》与服务条款；频次限制、账号风险由使用者承担。
- 本项目与哔哩哔哩官方无任何关联，未获其授权或认可。
- 情绪模型输出仅为程序内部状态，不构成心理学或医学判断。
- 记忆库与办公室存储的是使用者自己的数据，请自行备份。
- 若上述来源方认为本项目的使用方式不当，请联系删除或调整。

本项目自身采用 GNU GPLv3（GPL-3.0-only）许可，衍生修改须按同协议开源，详见 [LICENSE](LICENSE)。
