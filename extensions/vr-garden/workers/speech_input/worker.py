#!/usr/bin/env python3
"""speech_input worker —— 录音 WAV → 转写文本 + 语音情绪（CPU 同进程）。

协议（stdin/stdout 帧，见 framing.py 与 console-garden/src/models/subprocess/framing.rs）：
  请求头 {"v":1,"jobId":"speech_input-0","op":"transcribe","format":"wav","payloadBytes":N}
  载荷   = WAV 字节
  响应头 {"v":1,"jobId":"...","ok":true,"text":"...","emotion":{"label":"neutral","score":0.6}|null,
          "lang":"<|zh|>","senseVoiceEmotion":"<|NEUTRAL|>","asrMs":140,"emotionMs":300,"elapsedMs":450}
  emotion 可能为 null（emotion2vec 不可用/推理失败时的优雅降级，日志写 stderr）。

权重目录动态发现（零硬编码）：
  GARDEN_MODELS_DIR/speech_input/
    sherpa-onnx-sense-voice-*   （含 model.int8.onnx + tokens.txt）
    emotion2vec_seed            （含 model.pt + config.yaml + tokens.txt）
  未设 GARDEN_MODELS_DIR 时回退 <扩展根>/models。
线程数：GARDEN_ASR_THREADS（默认 4）。
"""

import os
import sys
import time
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from framing import read_frame, write_frame, log  # noqa: E402


def _models_root() -> str:
    env = os.environ.get("GARDEN_MODELS_DIR")
    if env:
        return os.path.abspath(env)
    here = os.path.dirname(os.path.abspath(__file__))
    ext_root = os.path.dirname(os.path.dirname(here))
    return os.path.join(ext_root, "models")


def _find_sense_voice_dir(models_root: str) -> str | None:
    base = os.path.join(models_root, "speech_input")
    if not os.path.isdir(base):
        return None
    cands = []
    for name in sorted(os.listdir(base)):
        d = os.path.join(base, name)
        if name.startswith("sherpa-onnx-sense-voice") and os.path.isdir(d):
            cands.append(d)
    # 优先完整（model.int8.onnx + tokens.txt）的目录
    for d in cands:
        if os.path.isfile(os.path.join(d, "model.int8.onnx")) and os.path.isfile(os.path.join(d, "tokens.txt")):
            return d
        for fn in os.listdir(d):
            if fn.endswith(".onnx") and os.path.isfile(os.path.join(d, "tokens.txt")):
                return d
    return cands[0] if cands else None


def _find_emotion_dir(models_root: str) -> str | None:
    base = os.path.join(models_root, "speech_input")
    if not os.path.isdir(base):
        return None
    for name in sorted(os.listdir(base)):
        d = os.path.join(base, name)
        if os.path.isdir(d) and (name.startswith("emotion2vec") or os.path.isfile(os.path.join(d, "model.pt"))):
            return d
    return None


def _find_vad_model(models_root: str) -> str | None:
    """Silero VAD 模型：GARDEN_MODELS_DIR/speech_input/vad/silero_vad.onnx（可选，缺了放行给 ASR）。"""
    base = os.path.join(models_root, "speech_input")
    if not os.path.isdir(base):
        return None
    # 先看约定的 vad/ 子目录，再兜底搜一层（*silero*vad*.onnx / silero_vad.onnx）
    preferred = os.path.join(base, "vad", "silero_vad.onnx")
    if os.path.isfile(preferred):
        return preferred
    for name in sorted(os.listdir(base)):
        d = os.path.join(base, name)
        if not os.path.isdir(d) or name == "vad":
            continue
        for fn in sorted(os.listdir(d)):
            low = fn.lower()
            if low.endswith(".onnx") and "vad" in low:
                return os.path.join(d, fn)
    return None


class AsrWorker:
    def __init__(self):
        self.engine = None
        self.load_error = None
        self.models_root = _models_root()
        self.threads = int(os.environ.get("GARDEN_ASR_THREADS", "4") or 4)

    def _ensure_engine(self):
        if self.engine is not None:
            return self.engine, None
        if self.load_error is not None:
            return None, self.load_error
        try:
            from asr_engine import SpeechInputEngine

            asr_dir = _find_sense_voice_dir(self.models_root)
            emo_dir = _find_emotion_dir(self.models_root)
            if asr_dir is None:
                raise FileNotFoundError(f"在 {os.path.join(self.models_root, 'speech_input')} 下找不到 sherpa-onnx-sense-voice-* 权重")
            log(f"SenseVoice dir={asr_dir}; emotion2vec dir={emo_dir}")
            t0 = time.time()
            eng = SpeechInputEngine(asr_dir, emo_dir or os.path.join(self.models_root, "speech_input", "emotion2vec_seed"),
                                    threads=self.threads, log=log,
                                    vad_model=_find_vad_model(self.models_root))
            if eng.recognizer is None:
                raise RuntimeError(f"SenseVoice 初始化失败：{eng.asr_error}")
            self.engine = eng
            log(f"engine ready in {time.time() - t0:.2f}s (threads={self.threads}, vad={'on' if eng.vad is not None else 'off/放行'})")
            return eng, None
        except Exception as e:
            self.load_error = f"{type(e).__name__}: {e}"
            log("engine load failed: " + traceback.format_exc())
            return None, self.load_error

    def handle(self, header: dict, payload: bytes):
        job = header.get("jobId", "")
        op = header.get("op", "")
        base = {"v": 1, "jobId": job}
        if op == "ping":
            return {**base, "ok": True, "pong": True}, b""
        if op != "transcribe":
            return {**base, "ok": False, "error": {"code": "unsupported_op", "message": f"不支持的 op：{op!r}"}}, b""
        if not payload:
            return {**base, "ok": False, "error": {"code": "bad_request", "message": "录音载荷为空"}}, b""
        eng, err = self._ensure_engine()
        if eng is None:
            return {**base, "ok": False, "error": {"code": "model_load_failed", "message": err or "模型加载失败"}}, b""
        t0 = time.time()
        try:
            from asr_engine import read_wav_mono16k

            mono, orig_sr, dur_s = read_wav_mono16k(payload)
        except Exception as e:
            log("wav decode failed: " + traceback.format_exc())
            return {**base, "ok": False, "error": {"code": "bad_audio", "message": f"WAV 解码失败：{type(e).__name__}: {e}"}}, b""
        # 2026-12-17：后端二次人声复核（迁自旧 vr-backend/src/vad.js）。
        # VAD 不可用 / 出错 ⇒ 放行给 ASR，不丢话；只有确认不是人声才跳过转写。
        vad_info = eng.vad_check(mono)
        if not vad_info.get("hasSpeech", True):
            log(f"VAD skip: speechSec={vad_info.get('speechSec')} totalSec={vad_info.get('totalSec')} "
                f"segments={vad_info.get('segments')} rms={vad_info.get('rms')} ms={vad_info.get('ms')}")
            return {
                **base,
                "ok": True,
                "text": "",
                "emotion": None,
                "lang": "",
                "senseVoiceEmotion": "",
                "asrMs": 0,
                "emotionMs": 0,
                "vad": vad_info,
                "vadSkipped": True,
                "note": f"VAD 判定不是人声（人声 {vad_info.get('speechSec')}s / 总 {vad_info.get('totalSec')}s）",
                "audioSeconds": round(dur_s, 3),
                "sampleRate": orig_sr,
                "elapsedMs": int(round((time.time() - t0) * 1000)),
            }, b""
        if not vad_info.get("ok", False):
            log(f"VAD unavailable, pass-through: {vad_info.get('error')}")
        try:
            tr = eng.transcribe(mono)
        except Exception as e:
            log("transcribe failed: " + traceback.format_exc())
            return {**base, "ok": False, "error": {"code": "transcribe_failed", "message": f"{type(e).__name__}: {e}"}}, b""
        emo, emo_ms = eng.emotion(mono)
        emotion_out = None
        if emo is not None:
            emotion_out = {"label": emo["label"], "score": float(emo["score"])}
        return {
            **base,
            "ok": True,
            "text": tr["text"],
            "emotion": emotion_out,
            "lang": tr.get("lang", ""),
            "senseVoiceEmotion": tr.get("senseVoiceEmotion", ""),
            "asrMs": tr.get("asrMs", 0),
            "emotionMs": emo_ms,
            "vad": vad_info,
            "vadSkipped": False,
            "audioSeconds": round(dur_s, 3),
            "sampleRate": orig_sr,
            "elapsedMs": int(round((time.time() - t0) * 1000)),
        }, b""


def main():
    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer
    worker = AsrWorker()
    log(f"speech_input worker started (pid={os.getpid()}, models_root={worker.models_root})")
    while True:
        try:
            header, payload = read_frame(stdin)
        except Exception as e:
            log(f"read_frame fatal: {e}")
            break
        if header is None:
            log("stdin EOF, exiting")
            break
        job = header.get("jobId", "")
        try:
            resp_header, resp_payload = worker.handle(header, payload)
        except Exception as e:
            log("unhandled: " + traceback.format_exc())
            resp_header = {"v": 1, "jobId": job, "ok": False, "error": {"code": "internal", "message": f"{type(e).__name__}: {e}"}}
            resp_payload = b""
        try:
            write_frame(stdout, resp_header, resp_payload)
        except Exception as e:
            log(f"write_frame fatal: {e}")
            break


if __name__ == "__main__":
    main()
