# 模型子进程入口

这三个是**重型模型子进程**，各自独立开关、默认全部关闭。

| 子进程 | 目录 | 干什么 | 默认 |
| --- | --- | --- | --- |
| `speech_input` | `speech_input/` | 语音转写（把玩家说的话变成文本）+ 语音情绪 | **关** |
| `speech_output` | `speech_output/` | 语音合成（把 AI 的话变成声音） | **关** |
| `motion` | `motion/` | 动作生成（按语义生成肢体动作） | **关** |

## 现状（2026-12-17 更新）

- `speech_output/`：**已接通**。`worker.py`（帧协议入口）+ `moss_tts_engine.py`（MOSS-TTS-Nano-100M-ONNX + MOSS-Audio-Tokenizer-Nano-ONNX，CPU ONNX）。
- `speech_input/`：**已接通**。`worker.py` + `asr_engine.py`（SenseVoiceSmall INT8 via sherpa-onnx + emotion2vec_seed via PyTorch CPU，`emotion2vec_rt/` 是去掉 funasr/omegaconf 依赖的独立移植包）。
- `motion/`：**未实现**，仍保持「未接通」：开关打开也会明确回报未配置，不伪造结果。

## 开关与热生效

开关仍是八个（`GET /v1/config/switches`、`POST /v1/config/switches`），默认「三模型全关 + 并发开」。
从 2026-12-17 起，**开关改动无需重启 console-garden 立即生效**：
- 打开开关：`configured=true` 的角色在下一次真实调用时按需拉起对应 worker；
- 关闭开关：console-garden 立即回收对应 worker 子进程通道（`kill_on_drop`），回到优雅跳过分支（不报错不阻塞）；
- `vrMode` 母开关联动仍由 `settings::resolve` 负责（开 ⇒ 三个模型开关全开；关 ⇒ 三个模型全关）。

## 自动发现（不再要求手写 program）

`console-garden` 启动时自动扫描 `GARDEN_WORKERS_DIR/<role>/worker.py` 与 `GARDEN_MODELS_DIR/<role>/...` 权重：

| 角色 | 入口 | 必需权重 |
| --- | --- | --- |
| `speech_output` | `workers/speech_output/worker.py` | `models/speech_output/MOSS-TTS-Nano-100M-ONNX/{browser_poc_manifest.json,tokenizer.model}`、`models/speech_output/MOSS-Audio-Tokenizer-Nano-ONNX/codec_browser_onnx_meta.json` |
| `speech_input` | `workers/speech_input/worker.py` | `models/speech_input/sherpa-onnx-sense-voice-*/*.onnx` + `tokens.txt`（`emotion2vec_seed/` 可选，缺了只把情绪降级为 `null`） |

- 三项都在位（入口 + 权重 + Python 运行时）⇒ 自动装配 `WorkerConfig`，`GET /v1/status` 的 `models[].configured = true`；
- 缺任意一项 ⇒ 不装配并在启动日志写明缺什么；
- 配置文件里手写了 `program` 时以手写为准；
- 运行时开关默认仍为 `false`，`available = configured && switch`，**关着绝不拉起子进程**。

Python 运行时发现顺序（零硬编码本机路径）：`GARDEN_PYTHON` 环境变量 → `workers/.venv/Scripts/python.exe`（或 `bin/python`）→ `PATH` 里的 `python`。

## Python 依赖与自带 venv

本机系统 Python（3.14.7）已有 `onnxruntime 1.31.1`、`numpy 2.5.4`、`scipy`、`torch 2.15.0+cpu`、`pyyaml`。
缺的轻量包（实测 cp314 轮子可用）装在扩展自带 venv `workers/.venv`：

```
python -m venv --system-site-packages extensions/vr-garden/workers/.venv
workers\.venv\Scripts\python.exe -m pip install sentencepiece==0.2.3 sherpa-onnx==2.0.4 soundfile==0.14.0
```

（`.venv/` 已在仓库 `.gitignore` 里忽略。）各 worker 依赖清单见 `speech_output/requirements.txt`、`speech_input/requirements.txt`。

## 帧协议（stdin/stdout）

一行 UTF-8 JSON 头部 + `payloadBytes` 字节原始载荷；日志一律走 stderr，stdout 只走协议帧。
与 `console-garden/src/models/subprocess/framing.rs` 严格对齐。

### speech_output

请求：
```json
{"v":1,"jobId":"speech_output-0","op":"synthesize","text":"你好呀","voiceId":"fish","voicePath":"D:/.../deepseek.wav","speed":1.0,"volume":1.0,"payloadBytes":0}
```
- `voicePath`：`VoiceStore::resolve(character)` 解析出的参考音色 WAV 绝对路径；缺省/不存在 → 回退模型内置声线（manifest `builtin_voices[0]`，Junhao），stderr 记日志。
- `speed`：0.5..2.0（WSOLA 变速不变调）；`volume`：0..=1（线性增益）。
- `lane`（0/1，2026-12-17 并发模式）：请求头带车道号，`jobId` 形如 `l1-speech_output-7`；active_slots=1 时调用方强制压回 lane 0。
- **并发形态（2026-12-18 评审 M1 实测）**：`console-garden` 的 `acquire(role, lane)` 按 `(SpeechOutput, lane)` 起**两个独立 OS 进程**，各自加载一份 `MossCodec`（单进程内的「共享」不跨进程）。实测一份 codec 加载 3.37 s、工作集 +123 MB（52.9 → 175.9 MB）；单进程加一套生成核后约 1.03 GB；两个完整进程并行总工作集约 1.96 GB。结论：多一份 codec 约占 6%，**不重写**为单进程双 lane。
- **加载错误隔离（L4）**：`TtsWorker.codec_error` 只记共享 `MossCodec` 加载失败（记住后不反复重试，两条车道都直接返回它）；`lane_errors[lane]` 记单车道生成核加载失败（不影响其他车道，该车道下次请求仍会重试，成功后清除）。

响应（载荷 = 整段 WAV，PCM16 48kHz 双声道）：
```json
{"v":1,"jobId":"...","ok":true,"chunks":[{"offset":0,"len":N,"durationMs":3606}],"sampleRate":48000,"channels":2,"frames":46,"voice":{...},"elapsedMs":2300}
```

### speech_input

请求：`{"v":1,"jobId":"speech_input-0","op":"transcribe","format":"wav","payloadBytes":N}` + WAV 载荷。

响应：
```json
{"v":1,"jobId":"...","ok":true,"text":"开饭时间早上9点至下午5点。","emotion":{"label":"neutral","score":1.0},"lang":"<|zh|>","senseVoiceEmotion":"<|NEUTRAL|>","asrMs":140,"emotionMs":300,"vad":{"ok":true,"hasSpeech":true,"vadHit":true,"loudEnough":false,"speechSec":3.93,"totalSec":5.592,"segments":1,"rms":0.13214,"ms":44,"error":null},"vadSkipped":false,"elapsedMs":450}
```
- `emotion` 取 emotion2vec_seed 9 类 softmax 的最大类（label 英文小写，`<unk>` 归为 `other`）；`emotion2vec_seed` 不可用/推理失败时为 `null`（转写照常返回）。
- **Silero VAD 二次人声复核（2026-12-17 加）**：解码 WAV 后先过 VAD，再决定是否转写（迁自旧 `vr-backend/src/vad.js` 的同一套判据）：
  - VAD 模型在 `GARDEN_MODELS_DIR/speech_input/vad/silero_vad.onnx`（可选）；缺失/加载失败时**放行给 ASR**（`vad.ok=false`, `hasSpeech=true`），不丢话。
  - 音频 < 0.1s：能量 RMS ≥ `0.15/2` 放行，否则拒。
  - 正常长度：人声时长 ≥ 0.25s（`vadHit`）或整体 RMS ≥ 0.15 兜底（`loudEnough`）即认为有人说话。
  - 判「不是人声」：直接返回 `ok:true, text:"", vadSkipped:true, asrMs:0`，不跑 SenseVoice/emotion2vec。
  - 注意 sherpa-onnx 2.0.4 Python 绑定的 `VoiceActivityDetector.front` 是**属性**（`v.front`），不是方法。
- 也支持 `{"op":"ping"}` 探活。

## 环境变量

| 变量 | 作用 |
| --- | --- |
| `GARDEN_MODELS_DIR` | 权重根目录（缺省 `<扩展根>/models`） |
| `GARDEN_WORKERS_DIR` | workers 根目录（缺省 `<扩展根>/workers`） |
| `GARDEN_PYTHON` | 覆盖 Python 解释器路径 |
| `GARDEN_TTS_THREADS` / `GARDEN_ASR_THREADS` | ONNX/torch 线程数（默认 4） |

## 权重放哪

不放也能跑（开关关着就行）。要用哪个就把权重放进：

```
extensions/vr-garden/models/speech_input/
extensions/vr-garden/models/speech_output/
extensions/vr-garden/models/motion/
```

`models/` 整个目录不进仓库也不进安装包（体积 + 第三方许可）。
扩展根目录的总览见 [`README.md`](../README.md)「目录清单」的 `models/` 一行；各 worker 的权重相对路径见上面「自动发现」一节的权重路径表。
（2026-12-18 UC-L3：原来指向的 `README.txt` 是上一轮文档同步前的重复旧版，已从版本库清理，统一读 `README.md`。）
