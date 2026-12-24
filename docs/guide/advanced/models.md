# 可选模型：从哪下载、放在哪里

源码仓库版、便携包与 Windows 安装版默认模型根均为程序根目录下的 `local/models/`（仅孤立运行态兜底 `%LOCALAPPDATA%\UnifiedConsole\models`），均可用 `CONSOLE_MODELS_ROOT` 覆盖。`UC.exe` 桌面端「快速开始引导」弹窗也提供实时检测与一键打开模型目录。以下资源均不随项目分发，先从不装模型的配置启动，再按需加模型。

| 项目 | 下载与放置 | 不装时 |
| --- | --- | --- |
| BGE 中文向量检索 | 从 [Xenova 的 ONNX 文件页](https://huggingface.co/Xenova/bge-small-zh-v1.5/tree/main)取 `tokenizer.json` 与 `onnx/model_quantized.onnx`（程序启动直接检查这两个文件；`config.json`、`special_tokens_map.json`、`tokenizer_config.json` 可一并保留），放到 `bge-small-zh-v1.5/` 下。底座是 [BAAI/bge-small-zh-v1.5](https://huggingface.co/BAAI/bge-small-zh-v1.5)。 | 用关键词检索；不要把精确命中当成语义检索已通过。 |
| 多语情绪模型 | [Horizon-Labs 模型文件页](https://huggingface.co/Horizon-Labs/multilingual-emotions-small/tree/main)供旧版来源参考。现行 Rust 代码未核实有该权重的运行时加载，不把它写成当前安装项。 | 现行 Rust 不加载这个旧模型。 |
| `goemotions-v1` | 无已核实的可分发来源，不提供下载或打包。 | 不使用此轮次成果判定模型。 |
| NRC-VAD 及项目派生词表（已退役） | 不需要。情绪系统 v3 使用结构化事实状态机，旧版 v1/v2 引擎与词表读取路径已退役移除。原始条款见[作者页](https://saifmohammad.com/WebPages/nrc-vad.html)（不在本项目提供副本）。 | v3 完全不使用词表。 |

当前情绪引擎 v3 不读取 `emotion-word-vad.json`，旧版 v1/v2 引擎及词表解析代码已移除。项目不提供该文件，不把其内容编译进程序，也不随包分发。旧提交与旧构建仍需按其实际内容核查。

下载时记录上游版本或提交号；在 PowerShell 用 `Get-FileHash <文件> -Algorithm SHA256`，对照同一版本、同一文件的上游 SHA-256（Hugging Face 大文件可查 LFS 指针）。没有可信的上游摘要，不要把自己算出的值称作上游校验。配置、分词器与 ONNX 权重来自同一版本；启动后确认所需的模型能力实际启用。

## Windows 上启用并验证语义检索

默认构建只保证关键词检索。要运行向量编码，额外编译带 `onnx` 特性的记忆库后端：

```powershell
cargo build --locked --release --workspace --features console-memory/onnx --manifest-path rust/Cargo.toml
$env:ORT_DYLIB_PATH = 'C:/your-local-models/onnxruntime.dll'
```

DLL 从 [ONNX Runtime 官方发行页](https://github.com/microsoft/onnxruntime/releases)取得，架构与当前程序一致，须匹配项目锁定的运行时 API（当前 `api-23`）。程序按顺序查找 `$env:ORT_DYLIB_PATH`、`models_root\onnxruntime.dll`（如 `local/models/onnxruntime.dll` 或 `%LOCALAPPDATA%\UnifiedConsole\models\onnxruntime.dll`）及可执行文件同级目录；使用独立模型目录时，放在对应模型根或显式设置绝对路径均可。DLL 与模型都不随仓库分发。首次加载失败会在当前进程缓存失败，改好配置后重新启动自己的测试实例。

启用 `onnx` 特性且模型与 DLL 就位后，静态条目的新建、正文编辑和消化会补算涉及条目的向量（仍严格跳过竞争档、永久层与交接）。指定维护者的 `/maint/static-merge` 仅在索引文本指纹变化时使目标旧向量失效并锁外异步补算；`/maint/static-reclassify` 仅改类目，不重算向量。严格维护模式不使用旧 `/consolidate`、`/buffer/digested` 或 `/tasks/:id/apply`。`POST /embed/backfill` 用于批量补齐历史未编码静态条目或强制重算。验收可用隔离库写入合成静态条目或跑一次 `/embed/backfill`，再用非事实式的不同表述查 `/recall`。看响应里的 `vector.used` 与回执计数；若为 false，读 `vector.reason` 诊断加载失败或该查询按策略跳过。只看到关键词命中不算语义检索验收。


## 自定义向量模型与 DirectML（0.2.1）

默认仍使用小模型量化权重、CPU，不要求 GPU。可在模型根建立本机私有 `embedding-config.json`（无需修改公开模板；不提交模型、DLL、数据或本机配置）。例如：

```json
{
  "modelDir": "bge-large-zh-v1.5",
  "modelFile": "onnx/model_fp16.onnx",
  "runtimeDll": "ort-directml/onnxruntime.dll",
  "provider": "directml"
}
```

- `modelDir` / `runtimeDll` 可为模型根相对路径或绝对路径；`modelFile` 相对于模型目录，未指定时默认模型优先量化文件，自定义目录优先 FP16、FP32 再量化文件。需匹配同一版本分词器。环境变量 `MEM3_EMBED_CONFIG`、`MEM3_MODEL`、`MEM3_MODEL_FILE`、`MEM3_EMBED_PROVIDER`、`MEM3_DML_DEVICE`、`ORT_DYLIB_PATH` 可作隔离运行覆盖；更改配置后重启。模型输出动态识别 FP32/FP16 及实际维度，CLS 池化和 L2 归一化口径不变。
- GPU 使用 [ONNX Runtime DirectML EP](https://onnxruntime.ai/docs/execution-providers/DirectML-ExecutionProvider.html)，选择高性能 GPU，必要时通过 `deviceId` 指定 DXGI 适配器编号。Windows 可从微软官方 [DirectML 版 NuGet](https://www.nuget.org/packages/Microsoft.ML.OnnxRuntime.DirectML) 取对应 API/架构的 onnxruntime.dll 及其依赖 [Microsoft.AI.DirectML](https://www.nuget.org/packages/Microsoft.AI.DirectML)（依赖同目录，核对包版本及签名）。模型默认不打包，可选 [BAAI/bge-large-zh-v1.5](https://huggingface.co/BAAI/bge-large-zh-v1.5) 的 [ONNX FP16 转换](https://huggingface.co/Xenova/bge-large-zh-v1.5/tree/a48549b3259a6165364f226599cd91f39923d5d5)。会话注册失败或运行失败时日常单次推理回退 CPU，`provider: "cpu"` 强制 CPU；CPU 默认限制 4 个线程（`MEM3_EMBED_CPU_THREADS` 可调至 1～8）。缺失运行时/模型如实降级。
- 查看 `/health` 或 `/stats` 的 `model.runtime.loaded`（实际 provider、dimension、fallbackReason/error）与 `indexFingerprint`；不能仅凭成功载入 DML DLL 宣称 GPU 推理已经运行。隔离 `--embedding-probe FIXTURE_JSON` 可用合成正反例评估延迟与阈值；`MEM3_EMBED_PROFILE` 可选择隔离探测的 ORT 性能分析文件前缀，切勿开启在日常会话。开放配置项 `recall-config.json` 的 `staticSemanticFloor` 默认 .65，和 `tauStatic` / `tauEpisodic` 一起按模型用影子回放校准，保持其他过滤与额度不变。

**不要用普通 backfill 跨模型覆盖向量。** 改模型或分词器后，启动时通过权重/分词器内容指纹及维度验证索引；不兼容时停用语义编码，保留词面检索。已存在旧向量时先备份数据库，使用候选配置在后台创建独立暂存索引：

```powershell
$env:MEM3_EMBED_CONFIG = 'D:/example/models/candidate.json'
.\console-memory.exe --reindex-prepare D:/example/data/memory/mem.db D:/example/upgrade/stage.db
```

程序仅只读源库，按照原索引口径编码静态层、现有合法历史静态向量及正式情景；不编码竞争档、永久层、交接或情景草稿。暂存库仅存向量/内容指纹和生成模型指纹；相同候选配置可重跑增量续算。选择 DirectML 进行全库重算时严格禁止 CPU 静默回退。确认完整、备份完成、没有活跃维护租约后，将候选设为正式本机配置，并增加 `"migrationStage": "D:/example/upgrade/stage.db"`，重启记忆服务。新服务启动前再次核对所有当前来源与指纹、同批次维度，在一个 SQLite 事务中替换两张向量表与索引指纹（所有原始记忆不动）；有新增/修改、缺行或不合法向量直接回滚并提示重新生成暂存。成功后移除 migrationStage 设置；同一模型重复启动不会重新应用旧批次。旧向量留在备份，可按原模型通过暂存迁移流程回退。
