# MiniRBT 玩家受话人模型 v3（冻结交付版）

训练日期 2026-12-18，交付给小猫猫做独立盲测与隔离接入。**未切正式默认开关**。

## 文件

| 文件 | 说明 | SHA256 |
|---|---|---|
| `model_int8.onnx` | INT8 动态量化分类器（10.2 MiB） | `66648b36c6d2adfa89cd81f80ae7e34ecb425572436f2f612d91300f6f90c17d` |
| `tokenizer.json` | Bert WordPiece 分词器（439 KB） | `e3664152464ac6604e88e0b5348cb0819f5e2b75dc0a3f976dd4ab5058441b01` |
| `config.json` | 阈值与预处理参数 | `fb0d6f36b9bd9abc1b61bfe5e55b12901091716de1e78e9fe431cfcc0d0e26d0` |
| `addr_engine.py` | 纯 ONNX Runtime + tokenizers 参考推理（0 torch） | `c886bab66003f1dac604da94f85dc2e80cb6ef69410834e2547d76f1f88eca4a` |

另附 fp32 `model.onnx`（41.5 MB）在 `D:\DSH-data\addr-colab-1218\model_v3\model.onnx`，仅供对照；推理用 int8。

## 模型与输入输出

- 基座 `hfl/minirbt-h256`（10.4M 参数，Apache-2.0），微调为 **每候选二分类**：`(text[:16], 候选名) -> logits[2] -> softmax[:,1] = P(该候选是受话人)`。
- 候选 = 当前在场成员卡的正式昵称（动态输入，不写死角色名/简称/唤醒词），另加一个固定候选 `全体`。
- 输入张量（int64）：`input_ids`、`attention_mask`、`token_type_ids`，动态 batch 与 seq，最大长度 64（实际文本截前 16 字符 + 候选名）。
- 输出：`logits` `[batch, 2]`。
- 阈值（开发集调出、已冻结）：`threshold=0.78`（个人候选），`threshold_all=0.3`（全体候选）。
- 决策：`all_score >= 0.3` → 全部在场成员（`all_execute=true`）；否则取个人分数 `>= 0.78` 的候选；重名（显示名 casefold 后重复）无法消歧时不强选该名，返回空交回现有注视/上下文路由。
- 映射回成员 ID 后按可听名单（`audible`）过滤。空结果与兜底投递由调用方分开记录。

## 调用示例

```python
from addr_engine import AddresseeClassifier
eng = AddresseeClassifier(r"<model_dir>", threads=4)
members = [{"id": "fish", "name": "大肥鱼"}, {"id": "antigravity", "name": "猫猫"}, {"id": "codex", "name": "Codex"}]
r = eng.resolve("大肥鱼，你去叫一下猫猫", members)   # 只用前 16 字
# -> {"targets": ["fish"], "all_execute": False, "scores": {...}, "all_score": 0.0, "ms": ~3}
r2 = eng.resolve("你们三个都过来", members)
# -> {"targets": ["fish","antigravity","codex"], "all_execute": True, ...}
```

`resolve(text, members, audible=None)`：`audible` 传 ID 列表时只返回可听者。

## 本地实测（Windows，CPU，workers/.venv Python 3.12 + onnxruntime 1.20.2）

- 体积：模型+分词器+配置合计 **10.61 MiB**（门槛 ≤50 MiB）。
- 冷启动：约 274 ms（建 session + 载分词器）。
- 预热后工作集增量：**+49.2 MiB**（门槛 ≤150 MiB），峰值 77.8 MiB。
- 三成员 500 次完整 `resolve`（分词+批量打分+映射）：**P50 2.71 ms / P95 5.16 ms / P99 10.04 ms**（门槛 P95 ≤50 ms）。

## 模型自身验证（开发/测试集，非独立盲测）

合成数据 `D:\DSH-data\addr-colab-1218\data_v3`：train 80000 / dev 6000 / test 6000，按名字池 + 句式家族隔离，截断 16 字后矛盾标签已丢弃。

| 集合 | 整集完全一致 | single | multi | all | delegate | no_call 误选 | delegate 误选 B |
|---|---|---|---|---|---|---|---|
| dev（调阈值） | 99.55% | 99.47% | 98.31% | 100% | 99.71% | 0.00% | 0.19% |
| test（本地 ONNX INT8） | **98.95%** | 97.92% | 97.54% | 100% | 99.45% | **0.00%** | **0.18%** |

- 顺序不变性：1500 例名单倒序，目标集合差异 0。
- 真实成员卡（大肥鱼/猫猫/Codex）与改名/5 人/单人场景自测 26/26 通过。
- 同音挑战集 80 例：79/80；重名挑战 8 例：8/8（不强选，返回空）。
- 旧 140 条开发题（仅回归对照，不参与训练）：134/140 = 95.7%。
- test 主要错例：包含关系（小珊 vs 小珊瑚）16、否定纠正 12、多人列举 15、英文/混合 3。

## 复现

- 训练脚本：`D:\DSH-data\addr-colab-1218\train.py`（Colab T4，4 epoch，lr 5e-5，batch 128，loss 降 0.001 后停；自动在 dev 上扫阈值并冻结）。
- 数据生成：`gen_data_v3.py`（`python gen_data_v3.py 80000 6000 6000`）。
- 导出：`export_onnx.py`（Colab CPU 会话，torch.onnx opset 14 fp32 → onnxruntime 动态量化 QUInt8）。
- 本地评估：`eval_local.py <model_dir> test|dev`、`eval_challenge.py`、`test_real_names.py`、`perf_test.py`、`eval_fixtures140.py`。
- 基座权重来源：HuggingFace `hfl/minirbt-h256`，revision `446e1b4012b10946f479563005700c54c9db3f7c`，许可 Apache-2.0（可随插件分发，保留许可与来源说明）。
- 微调权重：`D:\DSH-data\addr-colab-1218\out_v3_hf\model.safetensors`（41.4 MB，仅本机保留，供后续重导出）。

## 待小猫猫

独立盲测（文本 ≥1000 条、语音 ≥300 条 MOSS-TTS 走真实 VAD+SenseVoice+ONNX）与隔离 UC/Unity 回归。模型误判退给大肥鱼补训练，不加昵称特判。
