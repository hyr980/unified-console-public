# 可选模型：从哪下载、放在哪里

源码仓库版、便携包与 Windows 安装版默认模型根均为程序根目录下的 `local/models/`（仅孤立运行态兜底 `%LOCALAPPDATA%\UnifiedConsole\models`），均可用 `CONSOLE_MODELS_ROOT` 覆盖。`UC.exe` 桌面端「快速开始引导」弹窗也提供实时检测与一键打开模型目录。以下资源均不随项目分发，先从不装模型的配置启动，再按需加模型。

| 项目 | 下载与放置 | 不装时 |
| --- | --- | --- |
| BGE 中文向量检索 | 从 [Xenova 的 ONNX 文件页](https://huggingface.co/Xenova/bge-small-zh-v1.5/tree/main)取 `tokenizer.json` 与 `onnx/model_quantized.onnx`（程序启动直接检查这两个文件；`config.json`、`special_tokens_map.json`、`tokenizer_config.json` 可一并保留），放到 `bge-small-zh-v1.5/` 下。底座是 [BAAI/bge-small-zh-v1.5](https://huggingface.co/BAAI/bge-small-zh-v1.5)。 | 用关键词检索；不要把精确命中当成语义检索已通过。 |
| 多语情绪模型 | [Horizon-Labs 模型文件页](https://huggingface.co/Horizon-Labs/multilingual-emotions-small/tree/main)供旧版来源参考。现行 Rust 代码未核实有该权重的运行时加载，不把它写成当前安装项。 | 现行 Rust 不加载这个旧模型。 |
| `goemotions-v1` | 无已核实的可分发来源，不提供下载或打包。 | 不使用此轮次成果判定模型。 |
| NRC-VAD 及项目派生词表（仅旧版 `legacy` 回退） | 默认不需要。情绪系统 v3 默认使用结构化事实状态机（无需词表）；仅当显式设置 `CONSOLE_EMOTION_ENGINE=legacy` 回退旧版算术引擎时才读取。原始条款见[作者页](https://saifmohammad.com/WebPages/nrc-vad.html)（不在本项目提供副本）。 | v3 默认完全不使用词表；`legacy` 下缺文件时仅使用原有任务信号。 |

当前默认 v3 情绪引擎不读取 `emotion-word-vad.json`；仅当显式切回 `CONSOLE_EMOTION_ENGINE=legacy` 时，才会可选读取本机模型目录中的 `emotion-word-vad.json`（要求 UTF-8 JSON、≤ 64 KB、结构为 `{"table":[{"en","zh","v","a","d","category"},...]}` 且 `v/a/d` 在 `[-1, 1]`）。项目不提供该文件，不把其内容编译进程序，也不随包分发。旧提交与旧构建仍需按其实际内容核查。

下载时记录上游版本或提交号；在 PowerShell 用 `Get-FileHash <文件> -Algorithm SHA256`，对照同一版本、同一文件的上游 SHA-256（Hugging Face 大文件可查 LFS 指针）。没有可信的上游摘要，不要把自己算出的值称作上游校验。配置、分词器与 ONNX 权重来自同一版本；启动后确认所需的模型能力实际启用。

## Windows 上启用并验证语义检索

默认构建只保证关键词检索。要运行向量编码，额外编译带 `onnx` 特性的记忆库后端：

```powershell
cargo build --locked --release --workspace --features console-memory/onnx --manifest-path rust/Cargo.toml
$env:ORT_DYLIB_PATH = 'C:/your-local-models/onnxruntime.dll'
```

DLL 从 [ONNX Runtime 官方发行页](https://github.com/microsoft/onnxruntime/releases)取得，架构与当前程序一致，须匹配项目锁定的运行时 API（当前 `api-23`）。程序按顺序查找 `$env:ORT_DYLIB_PATH`、`models_root\onnxruntime.dll`（如 `local/models/onnxruntime.dll` 或 `%LOCALAPPDATA%\UnifiedConsole\models\onnxruntime.dll`）及可执行文件同级目录；使用独立模型目录时，放在对应模型根或显式设置绝对路径均可。DLL 与模型都不随仓库分发。首次加载失败会在当前进程缓存失败，改好配置后重新启动自己的测试实例。

启用 `onnx` 特性且模型与 DLL 就位后，向静态层新建、编辑、消化或合并条目（`/remember`、`/edit`、`/buffer/digested`、`/consolidate`、`/tasks/:id/apply`）会**同步补算该条向量**（仍严格跳过竞争档、永久层与交接）；`POST /embed/backfill` 用于批量补齐历史未编码静态条目或强制重算。验收可用隔离库写入合成静态条目或跑一次 `/embed/backfill`，再用非事实式的不同表述查 `/recall`。看响应里的 `vector.used` 与回执计数；若为 false，读 `vector.reason` 诊断加载失败或该查询按策略跳过。只看到关键词命中不算语义检索验收。

## 可选扩展模型（VR 花园）

若安装了可选扩展 `extensions/vr-garden/`，其语音转写（`speech_input`）、语音合成（`speech_output`）与动作生成（`motion`）模型权重独立存放在 `extensions/vr-garden/models/<role>/`，同样不进 Git、不随包分发；三个模型开关默认全关，未放权重也能在 2D 沙盘模式下完整运行非模型链路。详见 [VR 花园扩展说明](VR花园扩展说明.md)。
