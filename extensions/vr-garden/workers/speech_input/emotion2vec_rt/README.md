# emotion2vec_rt —— emotion2vec_seed 独立推理包

来源：FunASR `funasr/models/emotion2vec/*`（MIT License）
  https://github.com/modelscope/FunASR
  https://github.com/ddlBoJack/emotion2vec

本目录只做了三件事，算法与权重加载逻辑未改：
1. 把 `from funasr.models.emotion2vec.xxx` 改成包内相对 import；
2. `_shim.py` 提供最小 `OmegaConf`/`tables` 替身，免装 omegaconf 与整个 funasr 包；
3. `model.py` 去掉 `funasr.utils.load_utils` / `autocast` 的运行期依赖（推理时只用
   `Emotion2vec(...)` 构造 + `extract_features()` + `proj` 前向，见 `../asr_engine.py`）。

用法（由 `speech_input/asr_engine.py` 驱动）：
- `config.yaml` 的 `model_conf` 用 `_fix_types()` 修掉 YAML 把 `1e-05` 读成字符串的问题；
- `model.pt` 是 fairseq 风格 checkpoint：`d2v_model.*` 去掉前缀映射到模型，
  顶层 `proj.*`（9 类分类头）直接映射；
- 推理：16kHz 单声道 → `layer_norm` → `extract_features` → 对时间维取均值 → `proj` → softmax。
