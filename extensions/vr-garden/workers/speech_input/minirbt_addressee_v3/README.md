# MiniRBT 玩家受话人模型 v6（冻结交付版）

训练日期 2026-12-19，交付给小猫猫做独立盲测与隔离接入。**未切正式默认开关**。
范围说明（Codex #1605）：群呼选一人（如「大家谁来帮我拿一下」）已移出验收门槛，模型不针对该类特判。

## 文件

| 文件 | 说明 | SHA256 |
|---|---|---|
| `model_int8.onnx` | INT8 动态量化分类器（10.2 MiB） | `f215b173ced89fc3d5c094454c892a90c14cd6554bc07af4951129cb95e1c5eb` |
| `tokenizer.json` | Bert WordPiece 分词器（439 KB） | `e3664152464ac6604e88e0b5348cb0819f5e2b75dc0a3f976dd4ab5058441b01` |
| `config.json` | 阈值与预处理参数 | `9e92870f19f759b85241b3fa16c85938e06caa5096a7aafb3726df250eac0906` |
| `addr_engine.py` | 纯 ONNX Runtime + tokenizers 参考推理（0 torch） | `c886bab66003f1dac604da94f85dc2e80cb6ef69410834e2547d76f1f88eca4a` |

## 模型与输入输出

- 基座 `hfl/minirbt-h256`（10.4M 参数，Apache-2.0），微调为**每候选二分类**：`(text[:16], 候选名) -> logits[2] -> softmax[:,1] = P(该候选是受话人)`。
- 候选 = 当前在场成员卡的正式昵称（动态输入，不写死角色名/简称/唤醒词），另加固定候选 `全体`。
- 输入张量（int64）：`input_ids`、`attention_mask`、`token_type_ids`，动态 batch 与 seq，max_len=64，文本只取前 16 字符。
- 输出：`logits` `[batch, 2]`。
- 阈值（开发集调出、已冻结）：`threshold=0.94`（个人候选），`threshold_all=0.3`（全体候选）。
- 决策：`all_score >= 0.3` → 全部在场成员（`all_execute=true`）；否则取个人分数 `>= 0.94` 的候选；重名（显示名 casefold 后重复）不强选该名返回空，交给现有注视/上下文路由；映射回成员 ID 后按可听名单（`audible`）过滤。

## 调用示例

```python
from addr_engine import AddresseeClassifier
eng = AddresseeClassifier(r"<model_dir>", threads=4)
members = [{"id": "fish", "name": "大肥鱼"}, {"id": "antigravity", "name": "猫猫"}, {"id": "codex", "name": "Codex"}]
eng.resolve("大肥鱼，你去叫一下猫猫", members)      # -> targets ["fish"], all_execute False
eng.resolve("你们三个都过来", members)            # -> 全员, all_execute True
eng.resolve("南枝，你看看这盏落地灯是不是歪了", [{"id": "a", "name": "南枝"}])  # -> ["a"]
```

## 本地实测（Windows CPU，workers/.venv Python 3.12 + onnxruntime 1.20.2）

- 体积：模型+分词器+配置合计 10.61 MiB（门槛 ≤50 MiB）。
- 冷启动：约 274 ms；预热后工作集增量约 +49 MiB（门槛 ≤150 MiB）。
- 三成员 500 次完整调用：P50 ~2.7 ms / P95 ~5.2 ms（门槛 P95 ≤50 ms）。

## 模型自身验证（非独立盲测）

- 合成数据 `data_v6`（train 150000 / dev 6000 / test 6000，名字池+句式家族隔离，与盲测 v1/v2 前 16 字重叠=0）：dev 99.82%、test 99.87%，no_call 误选 0%，delegate 误选 B 0%。
- 独立盲测 v1（1060 条，含重复文本）：1060/1060。
- 文本回归集 v2（1080 条唯一文本）：**1075/1080 = 99.54%**；5 条错例全部是 `group_one_only`（整类 35 条移出验收范围，范围内 1045/1045。该集已用于指导补训，未见句式和语音链路另行验收）。

## 复现

- 数据生成：`gen_data_v6.py`（`python gen_data_v6.py 150000 6000 6000`）。
- 训练：`train.py`（Colab T4，4 epoch，lr 5e-5，batch 128；dev 扫阈值并冻结）。
- 导出：`export_onnx.py`（Colab CPU，opset 14 fp32 → onnxruntime 动态量化 QUInt8）。
- 评估：`eval_blind.py`、`eval_local.py`、`eval_challenge.py`、`perf_test.py`、`test_real_names.py`。
- 基座：HuggingFace `hfl/minirbt-h256`，revision `446e1b4012b10946f479563005700c54c9db3f7c`，Apache-2.0。
- 微调权重：`D:\DSH-data\addr-colab-1218\out_v6_hf\model.safetensors`（仅本机）。
