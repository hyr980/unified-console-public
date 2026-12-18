# 模型子进程入口

这三个是**重型模型子进程**，各自独立开关、默认全部关闭。

| 子进程 | 目录 | 干什么 | 默认 |
| --- | --- | --- | --- |
| `speech_input` | `speech_input/` | 语音转写（把玩家说的话变成文本）+ 语音情绪 | **关** |
| `speech_output` | `speech_output/` | 语音合成（把 AI 的话变成声音） | **关** |
| `motion` | `motion/` | 动作生成（按语义生成肢体动作） | **关** |

## 当前实现（2026-12-18）

- `speech_output/`：**已接通**。`worker.py`（帧协议入口）+ `moss_tts_engine.py`（MOSS-TTS-Nano-100M-ONNX + MOSS-Audio-Tokenizer-Nano-ONNX，CPU ONNX）。
- `speech_input/` 使用 SenseVoiceSmall INT8 和可选的 emotion2vec+ Base FP32 ONNX。
- `motion/` 使用 ARDY Mini 生成 Core27 BVH。花园服务将源动作重定向到目标角色。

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
| `speech_input` | `workers/speech_input/worker.py` | `models/speech_input/sherpa-onnx-sense-voice-*/*.onnx` + `tokens.txt`（`emotion2vec_onnx/emotion2vec_plus_base.onnx` 可选，缺了只把情绪降级为 `null`） |
| `motion` | `workers/motion/worker.py` | `models/motion/ARDY-mini/` 下的 `model.json`、`tokenizer/tokenizer.json`、`text_encoder.onnx`、`denoiser.onnx`、`decoder.onnx` |

- 三项都在位（入口 + 权重 + Python 运行时）⇒ 自动装配 `WorkerConfig`，`GET /v1/status` 的 `models[].configured = true`；
- 缺任意一项 ⇒ 不装配并在启动日志写明缺什么；
- 配置文件里手写了 `program` 时以手写为准；
- 运行时开关默认仍为 `false`，`available = configured && switch`，**关着绝不拉起子进程**。

Python 运行时发现顺序（零硬编码本机路径）：`GARDEN_PYTHON` 环境变量 → `workers/.venv/Scripts/python.exe`（或 `bin/python`）→ `PATH` 里的 `python`。

## Python 依赖与自带 venv

三个 worker 共用 Python 3.12 虚拟环境。首次安装时，在 Windows 仓库根目录运行以下命令。

```powershell
py -3.12 -m venv extensions/vr-garden/workers/.venv
extensions/vr-garden/workers/.venv/Scripts/python.exe -m pip install -r extensions/vr-garden/workers/requirements.txt
```

依赖清单包含 ONNX Runtime、CUDA 12 和 cuDNN 运行库。虚拟环境不入库。

## 帧协议（stdin/stdout）

一行 UTF-8 JSON 头部 + `payloadBytes` 字节原始载荷；日志一律走 stderr，stdout 只走协议帧。
与 `console-garden/src/models/subprocess/framing.rs` 严格对齐。

### motion

`garden_write.steps[].motionDurationSec` 与 `motion` 同级，默认 4 秒，范围 0.2–20 秒。HTTP 入口使用 `motion.durationSec`。花园按 20 fps 四舍五入到整帧，先按姿态、标签和时长查缓存。未命中时把完整英文描述交给模型。

以下请求生成 5.5 秒动作，使用第二条车道。请求载荷为空，成功响应的载荷为 BVH，头部包含 `frames`、`durationMs`、`lane` 和 `sourceSkeleton`。

```json
{"v":1,"jobId":"l1-motion-1","op":"generate_motion","prompt":"A person raises their right hand, waves twice and lowers it.","posture":"standing","frames":110,"activeSlots":2,"lane":1,"payloadBytes":0}
```

- 直接调用 worker 时，`frames` 优先于 `durationSec`。都省略时使用 `GARDEN_MOTION_FRAMES`，默认 80 帧。模型每个窗口生成 40 帧，较长动作会带着历史继续生成。
- `GARDEN_MOTION_LANES` 设置初始车道数，默认 1。控制台开启并发且至少两位 AI 在场时，请求携带 `activeSlots=2`，否则为 1。切换时先等待已提交任务完成，再增减生成核。第二路共用文本编码器，首次启用有额外加载时间。
- 更换版本时，更新花园服务、worker 和宿主实际调用的 MCP 程序。重连后通过 `console_tools(action="schema", name="garden_write")` 核对 `motionDurationSec.default` 为 4。

从仓库根目录验证协议和调度。Python 测试使用模拟模式，无需模型权重。

```powershell
cargo test --offline --manifest-path rust/Cargo.toml -p console-mcp
cargo test --offline --manifest-path extensions/vr-garden/console-garden/Cargo.toml
extensions/vr-garden/workers/.venv/Scripts/python.exe extensions/vr-garden/workers/motion/test_worker.py
```

2026-12-18 的 CUDA 实测中，同一进程先返回默认 80 帧，再双路返回 80 和 110 帧，最后切回单路返回 40 帧。Unity 角色播放观感和控制台开关的端到端联调仍待验收。

### speech_output

请求：
```json
{"v":1,"jobId":"speech_output-0","op":"synthesize","text":"你好呀","voiceId":"fish","voicePath":"D:/.../deepseek.wav","speed":1.0,"volume":1.0,"payloadBytes":0}
```
- `voicePath`：`VoiceStore::resolve(character)` 解析出的参考音色 WAV 绝对路径；缺省/不存在 → 回退模型内置声线（manifest `builtin_voices[0]`，Junhao），stderr 记日志。
- `speed`：0.5..2.0（WSOLA 变速不变调）；`volume`：0..=1（线性增益）。
- `lane`（0/1，2026-12-17 并发模式）：请求头带车道号，`jobId` 形如 `l1-speech_output-7`；active_slots=1 时调用方强制压回 lane 0。
- 两条语音车道共用一个进程和一份 `MossCodec`，各自按需加载生成核。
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
- `emotion` 取 emotion2vec+ Base ONNX 9 类 softmax 的最大类（label 英文小写，`<unk>` 归为 `other`）；`emotion2vec+ Base ONNX` 不可用/推理失败时为 `null`（转写照常返回）。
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
| `GARDEN_TTS_THREADS` / `GARDEN_ASR_THREADS` | ONNX 线程数（默认 4） |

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

### 受话人模型（MiniRBT v6，常驻于 `speech_input` 同进程）

- **底座与许可**：HuggingFace `hfl/minirbt-h256`（revision `446e1b4012b10946f479563005700c54c9db3f7c`，许可 `Apache-2.0`），CPU INT8 ONNX，0 PyTorch，仅依赖 `onnxruntime` + `tokenizers` + `numpy`。
- **安装路径**：`GARDEN_MODELS_DIR/speech_input/minirbt_addressee_v3/`（缺省 `extensions/vr-garden/models/speech_input/minirbt_addressee_v3/`，`models/` 不入库）。
- **冻结权重 SHA256**：
  - `model_int8.onnx`（10.2 MiB）：`f215b173ced89fc3d5c094454c892a90c14cd6554bc07af4951129cb95e1c5eb`
  - `tokenizer.json`（439 KB）：`e3664152464ac6604e88e0b5348cb0819f5e2b75dc0a3f976dd4ab5058441b01`
  - `config.json`：`9e92870f19f759b85241b3fa16c85938e06caa5096a7aafb3726df250eac0906`
- **默认开关与启用方式**：正式默认关闭（`GARDEN_ADDRESSEE_ONNX=0`）。隔离 QA 验收可通过启动前设 `GARDEN_ADDRESSEE_ONNX=1` 或在回环调试接口调用 `POST /v1/debug/addressee-onnx {"enabled":true}` 启用（不写盘、不改正式默认）。
- **判定与回退规则**：
  - 只判玩家说话开头 `text[:16]`，动态读取 UC 成员卡显示名（空回退 `id`）与 `全体`，阈值从 `config.json` 读取（`threshold=0.94`、`threshold_all=0.3`）。
  - 成员显示名重名时返回空目标；模型返回空结果时自动回退现有注视/近期对话/最近空闲上下文路由；缺失或异常时自动降级回本地规则路由，不阻断 ASR/E2V 主链路。
  - Agent 间 `@ ID`（`speaker_id != "player"`）不进模型。
  - 上帝视角 `routed` 事件与投递回包同时记录模型调用标记、原始目标（`modelInvoked` / `modelTargets` / `modelReason`）和最终路由目标（`targets` / `routeReason`），以及透传的 E2V 情绪（`emotion`）。
