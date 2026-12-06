# 可选模型：从哪下载、放在哪里

默认模型根为 `local/models/`，可用 `CONSOLE_MODELS_ROOT` 覆盖。以下资源均不随项目分发。先从不装模型的配置启动，再按需加模型。

| 项目 | 下载与放置 | 不装时 |
| --- | --- | --- |
| BGE 中文向量检索 | 从 [Xenova 的 ONNX 文件页](https://huggingface.co/Xenova/bge-small-zh-v1.5/tree/main)取 `config.json`、`special_tokens_map.json`、`tokenizer_config.json`、`tokenizer.json`，放到 `bge-small-zh-v1.5/`，并保留 `onnx/model_quantized.onnx` 的子目录。底座是 [BAAI/bge-small-zh-v1.5](https://huggingface.co/BAAI/bge-small-zh-v1.5)。 | 用关键词检索；不要把精确命中当成语义检索已通过。 |
| 多语情绪模型 | [Horizon-Labs 模型文件页](https://huggingface.co/Horizon-Labs/multilingual-emotions-small/tree/main)供旧版来源参考。现行 Rust 代码未核实有该权重的运行时加载，不把它写成当前安装项。 | 现行 Rust 不加载这个旧模型。 |
| `goemotions-v1` | 无已核实的可分发来源，不提供下载或打包。 | 不使用此轮次成果判定模型。 |
| NRC-VAD 及项目派生词表 | 默认留空。原始条款见[作者页](https://saifmohammad.com/WebPages/nrc-vad.html)；仅在符合自己授权的情况下使用，不在本项目提供副本。 | 未提供本机文件时不使用词表。 |

当前 Rust 可选读取本机模型目录中的 `emotion-word-vad.json`。项目不提供该文件，不把其内容编译进程序，也不随包分发；缺文件或格式无效时只使用原有任务信号。旧提交与旧构建仍需按其实际内容核查。

下载时记录上游版本或提交号；在 PowerShell 用 `Get-FileHash <文件> -Algorithm SHA256`，对照同一版本、同一文件的上游 SHA-256（Hugging Face 大文件可查 LFS 指针）。没有可信的上游摘要，不要把自己算出的值称作上游校验。配置、分词器与 ONNX 权重来自同一版本；启动后确认所需的模型能力实际启用。
