"""SenseVoiceSmall INT8（sherpa-onnx）+ emotion2vec_seed（PyTorch CPU）推理引擎。

职责：
  - 输入任意 WAV 字节 → 解码为单声道 float32；不是 16kHz 就线性重采样到 16kHz。
  - 转写：sherpa_onnx.OfflineRecognizer.from_sense_voice，zh/en/ja/ko/yue 自动语种、带 ITN 标点。
  - 情绪：emotion2vec_seed（emotion2vec_rt 独立移植包）→ 9 类 softmax → 取最大类为 {label, score}。
    若 emotion2vec 加载失败（缺 torch、权重损坏等）→ 优雅降级为 emotion=None 并写清晰日志；
    转写结果照常返回。
"""

from __future__ import annotations

import io
import os
import sys
import time

import numpy as np

try:
    import soundfile as sf
except Exception:  # pragma: no cover
    sf = None

ASR_SAMPLE_RATE = 16000

# emotion2vec tokens.txt 里的标签是「中文/english」双语，取斜杠后的英文作为协议 label
_EMO_LABEL_ALIASES = {
    "angry": "angry",
    "disgusted": "disgusted",
    "fearful": "fearful",
    "happy": "happy",
    "neutral": "neutral",
    "other": "other",
    "sad": "sad",
    "surprised": "surprised",
    "unk": "other",
}


def read_wav_mono16k(wav_bytes: bytes):
    """WAV 字节 → (float32 mono 16kHz, 原采样率, 原时长秒)。"""
    if not wav_bytes:
        raise ValueError("录音载荷为空")
    if sf is not None:
        data, sr = sf.read(io.BytesIO(wav_bytes), dtype="float32", always_2d=True)
    else:  # 兜底：仅 16-bit PCM
        import wave

        with wave.open(io.BytesIO(wav_bytes), "rb") as w:
            ch, sw, sr, raw = w.getnchannels(), w.getsampwidth(), w.getframerate(), w.readframes(w.getnframes())
        if sw != 2:
            raise ValueError(f"soundfile 不可用且不是 16-bit PCM（sampwidth={sw}）")
        data = np.frombuffer(raw, dtype="<i2").astype(np.float32).reshape(-1, ch) / 32768.0
    if data.ndim == 2 and data.shape[1] > 1:
        data = data.mean(axis=1)
    else:
        data = data.reshape(-1)
    data = np.ascontiguousarray(data.astype(np.float32))
    orig_sr = int(sr)
    if orig_sr != ASR_SAMPLE_RATE and data.size > 0:
        n_out = max(1, int(round(data.size * ASR_SAMPLE_RATE / float(orig_sr))))
        idx = np.linspace(0.0, data.size - 1, num=n_out, dtype=np.float64)
        data = np.interp(idx, np.arange(data.size, dtype=np.float64), data.astype(np.float64)).astype(np.float32)
    return data, orig_sr, float(len(data)) / ASR_SAMPLE_RATE


def _fix_types(o):
    if isinstance(o, dict):
        return {k: _fix_types(v) for k, v in o.items()}
    if isinstance(o, list):
        return [_fix_types(v) for v in o]
    if isinstance(o, str):
        try:
            return float(o) if ("e" in o.lower() or "." in o) else int(o)
        except ValueError:
            return o
    return o


class SpeechInputEngine:
    """常驻引擎：SenseVoice + emotion2vec_seed + Silero VAD 复核（可选）。"""

    def __init__(self, asr_dir: str, emotion_dir: str, threads: int = 4, log=None, vad_model: str | None = None):
        self.asr_dir = os.path.abspath(asr_dir)
        self.emotion_dir = os.path.abspath(emotion_dir)
        self.threads = max(1, int(threads))
        self.log = log or (lambda *_a, **_k: None)
        self.recognizer = None
        self.asr_error = None
        self.emo_model = None
        self.emo_labels = []
        self.emo_error = None
        # Silero VAD（2026-12-17）：后端二次人声复核（迁自旧 vr-backend/src/vad.js）。
        # 模型路径由 worker 按 GARDEN_MODELS_DIR/speech_input/vad/silero_vad.onnx 动态发现。
        self.vad_model_path = os.path.abspath(vad_model) if vad_model else None
        self.vad = None
        self.vad_error = None
        self._load_asr()
        self._load_emotion()
        if self.vad_model_path:
            self._load_vad()

    # ── Silero VAD ──────────────────────────────────────────────────────
    def _load_vad(self):
        """加载 Silero VAD。失败不致命：`vad_check` 会走「放行」分支，不丢话。"""
        try:
            import sherpa_onnx

            if not os.path.isfile(self.vad_model_path):
                raise FileNotFoundError(f"VAD 模型文件不存在：{self.vad_model_path}")
            t0 = time.time()
            cfg = sherpa_onnx.VadModelConfig()
            cfg.silero_vad.model = self.vad_model_path
            cfg.silero_vad.threshold = 0.5
            cfg.silero_vad.min_silence_duration = 0.35
            cfg.silero_vad.min_speech_duration = 0.25
            cfg.silero_vad.max_speech_duration = 30
            cfg.silero_vad.window_size = 512
            cfg.sample_rate = ASR_SAMPLE_RATE
            cfg.num_threads = 1  # CPU 单线程，够用且不抢资源
            cfg.provider = "cpu"  # 不吃显卡
            cfg.debug = False
            # 与旧 vad.js 同参数：30 秒缓冲，一次喂 1 秒再 flush
            self.vad = sherpa_onnx.VoiceActivityDetector(cfg, buffer_size_in_seconds=30)
            self.log(f"Silero VAD ready in {time.time() - t0:.2f}s ({self.vad_model_path})")
        except Exception as e:
            self.vad = None
            self.vad_error = f"{type(e).__name__}: {e}"
            self.log("Silero VAD load failed (将放行给 ASR，不丢话): " + self.vad_error)

    def vad_check(self, mono: np.ndarray, energy_gate: float = 0.15) -> dict:
        """人声复核，规则对齐旧 vr-backend/src/vad.js：

        - VAD 不可用 / 出错 ⇒ 放行（hasSpeech=True），宁可多跑一次 ASR 也不要把话说丢。
        - 音频 < 0.1 秒：VAD 判不准；能量 ≥ energy_gate/2 放行（很响的短应答），否则拒。
        - 正常长度：喂 sherpa VoiceActivityDetector（16k），统计切除静音后的人声时长；
          人声 ≥ 0.25 秒 或 整体 RMS ≥ energy_gate 即认为有人说话。
        """
        import numpy as np

        t0 = time.time()
        if self.vad is None:
            return {
                "ok": False, "hasSpeech": True, "vadHit": False, "loudEnough": False,
                "speechSec": 0.0, "totalSec": round(float(mono.size) / ASR_SAMPLE_RATE, 3),
                "segments": 0, "rms": 0.0, "ms": 0, "error": self.vad_error or "VAD 未加载",
            }
        try:
            n = int(mono.size)
            total_sec = n / float(ASR_SAMPLE_RATE)
            rms = float(np.sqrt(np.mean(np.square(mono.astype(np.float64))))) if n else 0.0
            if n < 1600:
                short_loud = rms >= (energy_gate / 2.0)
                return {
                    "ok": True, "hasSpeech": bool(short_loud), "vadHit": False, "loudEnough": bool(short_loud),
                    "tooShort": True, "speechSec": 0.0, "totalSec": round(total_sec, 3),
                    "segments": 0, "rms": round(rms, 5), "ms": int(round((time.time() - t0) * 1000)), "error": None,
                }
            v = self.vad
            v.reset()
            # 一次喂 1 秒，避免单次拷贝过大（与旧 vad.js 的 CHUNK=16000 一致）
            chunk = ASR_SAMPLE_RATE
            for i in range(0, n, chunk):
                seg = np.ascontiguousarray(mono[i:i + chunk], dtype=np.float32)
                v.accept_waveform(seg)
            v.flush()
            segments = 0
            speech_samples = 0
            while not v.empty():
                # ⚠️ sherpa-onnx 2.0.4 的 Python 绑定：`front` 是**属性**（返回 SpeechSegment），
                # 不是旧 JS 里的方法 front()；写成 v.front() 会 TypeError: SpeechSegment not callable。
                seg = v.front
                segments += 1
                seg_samples = seg.samples if hasattr(seg, "samples") else seg
                speech_samples += len(seg_samples)
                v.pop()
            speech_sec = speech_samples / float(ASR_SAMPLE_RATE)
            vad_hit = segments > 0 and speech_sec >= 0.25
            loud_enough = rms >= energy_gate
            return {
                "ok": True, "hasSpeech": bool(vad_hit or loud_enough), "vadHit": bool(vad_hit),
                "loudEnough": bool(loud_enough), "speechSec": round(speech_sec, 3),
                "totalSec": round(total_sec, 3), "segments": segments, "rms": round(rms, 5),
                "ms": int(round((time.time() - t0) * 1000)), "error": None,
            }
        except Exception as e:
            # 与旧实现一致：VAD 自己出错 ⇒ 放行，不把话丢掉
            self.log("vad check failed (放行给 ASR): " + f"{type(e).__name__}: {e}")
            return {
                "ok": False, "hasSpeech": True, "vadHit": False, "loudEnough": False,
                "speechSec": 0.0, "totalSec": round(float(mono.size) / ASR_SAMPLE_RATE, 3),
                "segments": 0, "rms": 0.0, "ms": int(round((time.time() - t0) * 1000)),
                "error": f"{type(e).__name__}: {e}",
            }

    # ── 加载 ────────────────────────────────────────────────────────────
    def _load_asr(self):
        try:
            import sherpa_onnx

            t0 = time.time()
            model_path = os.path.join(self.asr_dir, "model.int8.onnx")
            tokens_path = os.path.join(self.asr_dir, "tokens.txt")
            if not os.path.isfile(model_path):
                raise FileNotFoundError(f"缺少 SenseVoice 模型：{model_path}")
            self.recognizer = sherpa_onnx.OfflineRecognizer.from_sense_voice(
                tokens=tokens_path,
                model=model_path,
                num_threads=self.threads,
                use_itn=True,
                language="auto",
                debug=False,
            )
            self.log(f"SenseVoice ready in {time.time() - t0:.2f}s ({self.asr_dir})")
        except Exception as e:
            self.asr_error = f"{type(e).__name__}: {e}"
            self.log("SenseVoice load failed: " + self.asr_error)

    def _load_emotion(self):
        try:
            import torch
            import yaml

            t0 = time.time()
            cfg_path = os.path.join(self.emotion_dir, "config.yaml")
            ckpt_path = os.path.join(self.emotion_dir, "model.pt")
            tok_path = os.path.join(self.emotion_dir, "tokens.txt")
            for p in (cfg_path, ckpt_path, tok_path):
                if not os.path.isfile(p):
                    raise FileNotFoundError(f"缺少 emotion2vec 文件：{p}")
            with open(cfg_path, "r", encoding="utf-8") as f:
                cfg = yaml.safe_load(f)
            model_conf = _fix_types(cfg["model_conf"])
            labels = [ln.strip() for ln in open(tok_path, "r", encoding="utf-8") if ln.strip()]
            # 延迟到用时再 import，避免 torch/sherpa 同时导入争抢（也便于缺 torch 时只降级情绪）
            sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
            from emotion2vec_rt.model import Emotion2vec

            model = Emotion2vec(model_conf=model_conf, vocab_size=len(labels))
            sd = torch.load(ckpt_path, map_location="cpu", weights_only=False)["model"]
            mapped = {}
            for k, v in sd.items():
                if k.startswith("d2v_model."):
                    mapped[k[len("d2v_model."):]] = v
                elif k.startswith("proj."):
                    # 分类头 proj 在 checkpoint 里是顶层键（不在 d2v_model. 前缀下）
                    mapped[k] = v
            missing = model.load_state_dict(mapped, strict=False)
            # 训练用 decoder 的权重在推理路径用不到；除它之外不该有缺失
            bad_missing = [k for k in missing.missing_keys if ".decoder." not in k]
            if bad_missing:
                raise RuntimeError(f"emotion2vec 权重缺失关键键：{bad_missing[:5]}")
            model.eval()
            self.emo_model = model
            self.emo_labels = labels
            self.emo_torch = torch
            self.log(f"emotion2vec ready in {time.time() - t0:.2f}s ({len(labels)} labels)")
        except Exception as e:
            self.emo_error = f"{type(e).__name__}: {e}"
            self.log("emotion2vec load failed (降级为 emotion=None): " + self.emo_error)

    # ── 转写 ────────────────────────────────────────────────────────────
    def transcribe(self, mono: np.ndarray):
        if self.recognizer is None:
            raise RuntimeError(f"SenseVoice 不可用：{self.asr_error}")
        t0 = time.time()
        stream = self.recognizer.create_stream()
        stream.accept_waveform(ASR_SAMPLE_RATE, mono)
        self.recognizer.decode_stream(stream)
        r = stream.result
        text = (r.text or "").strip()
        sv_emotion = str(getattr(r, "emotion", "") or "").strip()
        lang = str(getattr(r, "lang", "") or "").strip()
        return {"text": text, "senseVoiceEmotion": sv_emotion, "lang": lang, "asrMs": int(round((time.time() - t0) * 1000))}

    # ── 情绪 ────────────────────────────────────────────────────────────
    def emotion(self, mono: np.ndarray):
        """返回 (emotion: dict|None, emoMs)。失败返回 None（降级），不抛异常打断转写。"""
        if self.emo_model is None:
            return None, 0
        try:
            torch = self.emo_torch
            t0 = time.time()
            max_samples = 320000  # 训练 cfg.task.max_sample_size：20s @16k
            clip = mono[:max_samples] if mono.size > max_samples else mono
            if clip.size < 1600:  # <0.1s 几乎无内容，模型给的结果没意义
                return None, 0
            x = torch.from_numpy(np.ascontiguousarray(clip, dtype=np.float32))
            x = torch.nn.functional.layer_norm(x, x.shape).view(1, -1)
            with torch.no_grad():
                feats = self.emo_model.extract_features(x, padding_mask=None)
                h = feats["x"].mean(dim=1)
                logits = self.emo_model.proj(h)
                probs = torch.softmax(logits, dim=-1)[0].tolist()
            best_i = int(np.argmax(probs))
            raw_label = self.emo_labels[best_i]
            name = raw_label.split("/")[-1].strip().lower() if "/" in raw_label else raw_label.strip().lower()
            label = _EMO_LABEL_ALIASES.get(name, name)
            score = float(np.clip(probs[best_i], 0.0, 1.0))
            return {
                "label": label,
                "score": score,
                "rawLabel": raw_label,
                "scores": {self.emo_labels[i]: float(probs[i]) for i in range(len(self.emo_labels))},
            }, int(round((time.time() - t0) * 1000))
        except Exception as e:
            self.log("emotion inference failed (降级 emotion=None): " + f"{type(e).__name__}: {e}")
            return None, 0
