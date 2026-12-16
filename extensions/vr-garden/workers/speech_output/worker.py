#!/usr/bin/env python3
"""speech_output worker —— 文本 → MOSS-TTS-Nano ONNX 合成 WAV（CPU）。

协议（stdin/stdout 帧，见 framing.py 与 console-garden/src/models/subprocess/framing.rs）：
  请求头 {"v":1,"jobId":"speech_output-0","op":"synthesize","text":"...",
          "voiceId":"fish","voicePath":"D:/.../deepseek.wav","speed":1.0,"volume":1.0}
  响应头 {"v":1,"jobId":"...","ok":true,"chunks":[{"offset":0,"len":N,"durationMs":ms}],
          "sampleRate":48000,"channels":2,"voice":{...},"elapsedMs":ms}
  载荷 = 整段 WAV 字节（PCM16 48kHz 双声道）。

目录解析（零硬编码本机路径）：
  - 权重：GARDEN_MODELS_DIR/speech_output/MOSS-TTS-Nano-100M-ONNX 与 MOSS-Audio-Tokenizer-Nano-ONNX
    （未设 GARDEN_MODELS_DIR 时回退到 <扩展根>/models）
  - 线程数：GARDEN_TTS_THREADS（默认 4）
日志一律走 stderr；stdout 只写协议帧。
"""

import io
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
    # workers/speech_output/worker.py → ext_root/models
    here = os.path.dirname(os.path.abspath(__file__))
    ext_root = os.path.dirname(os.path.dirname(here))
    return os.path.join(ext_root, "models")


class TtsWorker:
    def __init__(self):
        self.engine = None
        self.load_error = None
        self.models_root = _models_root()
        self.tts_dir = os.path.join(self.models_root, "speech_output", "MOSS-TTS-Nano-100M-ONNX")
        self.codec_dir = os.path.join(self.models_root, "speech_output", "MOSS-Audio-Tokenizer-Nano-ONNX")
        self.threads = int(os.environ.get("GARDEN_TTS_THREADS", "4") or 4)

    def _ensure_engine(self):
        if self.engine is not None:
            return self.engine, None
        if self.load_error is not None:
            return None, self.load_error
        try:
            from moss_tts_engine import MossTtsEngine

            for d, what in ((self.tts_dir, "MOSS-TTS-Nano-100M-ONNX"), (self.codec_dir, "MOSS-Audio-Tokenizer-Nano-ONNX")):
                if not os.path.isdir(d):
                    raise FileNotFoundError(f"缺少权重目录 {what}：{d}")
            t0 = time.time()
            eng = MossTtsEngine(self.tts_dir, self.codec_dir, threads=self.threads, log=log)
            log(f"engine ready in {time.time() - t0:.2f}s (models={self.models_root}, threads={self.threads})")
            self.engine = eng
            return eng, None
        except Exception as e:
            self.load_error = f"{type(e).__name__}: {e}"
            log("engine load failed: " + traceback.format_exc())
            return None, self.load_error

    def handle(self, header: dict, payload: bytes):
        """返回 (response_header: dict, response_payload: bytes)。"""
        job = header.get("jobId", "")
        op = header.get("op", "")
        base = {"v": 1, "jobId": job}
        if op == "ping":
            return {**base, "ok": True, "pong": True}, b""
        if op != "synthesize":
            return {**base, "ok": False, "error": {"code": "unsupported_op", "message": f"不支持的 op：{op!r}"}}, b""
        text = (header.get("text") or "").strip()
        if not text:
            return {**base, "ok": False, "error": {"code": "bad_request", "message": "text 为空"}}, b""
        eng, err = self._ensure_engine()
        if eng is None:
            return {**base, "ok": False, "error": {"code": "model_load_failed", "message": err or "模型加载失败"}}, b""
        voice_path = header.get("voicePath") or header.get("voice_path") or None
        speed = header.get("speed", 1.0)
        volume = header.get("volume", 1.0)
        try:
            speed = float(speed) if speed is not None else 1.0
            volume = float(volume) if volume is not None else 1.0
        except Exception:
            speed, volume = 1.0, 1.0
        seed = header.get("seed")
        t0 = time.time()
        try:
            r = eng.synthesize(text, voice_path=voice_path, speed=speed, volume=volume,
                               seed=int(seed) if seed is not None else None)
        except Exception as e:
            log("synthesize failed: " + traceback.format_exc())
            return {**base, "ok": False, "error": {"code": "synthesis_failed", "message": f"{type(e).__name__}: {e}"}}, b""
        wav = r["wav"]
        voice = r.get("voice") or {}
        if voice.get("fallback"):
            log("voice fallback: " + str(voice.get("reason") or ""))
        return {
            **base,
            "ok": True,
            "chunks": [{"offset": 0, "len": len(wav), "durationMs": r["durationMs"]}],
            "sampleRate": r["sampleRate"],
            "channels": r["channels"],
            "frames": r["frames"],
            "voice": voice,
            "elapsedMs": int(round((time.time() - t0) * 1000)),
        }, wav


def main():
    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer
    worker = TtsWorker()
    log(f"speech_output worker started (pid={os.getpid()}, models_root={worker.models_root})")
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
