#!/usr/bin/env python3
"""speech_output worker —— 文本 → MOSS-TTS-Nano ONNX 合成 WAV（CPU）。

协议（stdin/stdout 帧，见 framing.py 与 console-garden/src/models/subprocess/framing.rs）：
  请求头 {"v":1,"jobId":"speech_output-0","op":"synthesize","text":"...",
          "voiceId":"fish","voicePath":"D:/.../deepseek.wav","speed":1.0,"volume":1.0,
          "lane":0}
  响应头 {"v":1,"jobId":"...","ok":true,"chunks":[{"offset":0,"len":N,"durationMs":ms}],
          "sampleRate":48000,"channels":2,"voice":{...},"elapsedMs":ms}
  载荷 = 整段 WAV 字节（PCM16 48kHz 双声道）。

并发模式（2026-12-17）：
  - 一个 worker 进程内：**编解码器（Audio-Tokenizer encode/decode）只加载一份**（共享），
    生成核（MOSS-TTS prefill/decode_step/local_fixed_sampled_frame）按 lane 各一套（懒加载）。
  - 每个请求头带 `lane`（0 或 1），由线程池按 lane 并发执行；响应由写锁保护按帧写回。
  - 环境变量 GARDEN_WORKER_LANE 只表示父进程拉起本进程时的默认车道（0/1），
    真正路由以请求头的 lane 为准（缺省用默认车道）。
  - 并发与错误隔离：当前按单进程多车道复用，同一 worker 进程内共享一份 codec，
    按请求头 `lane`（0/1）路由到各自生成核。
    本文件的 `codec_error`（共享 codec 失败，5s 冷却后允许重试）与 `lane_errors`（按车道记，可重试）
    用于隔离单车道加载故障（见 L4 修复）。

目录解析（零硬编码本机路径）：
  - 权重：GARDEN_MODELS_DIR/speech_output/MOSS-TTS-Nano-100M-ONNX 与 MOSS-Audio-Tokenizer-Nano-ONNX
    （未设 GARDEN_MODELS_DIR 时回退到 <扩展根>/models）
  - 线程数：GARDEN_TTS_THREADS（默认 4）
日志一律走 stderr；stdout 只写协议帧。
"""

import concurrent.futures
import io
import os
import sys
import threading
import time
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from framing import read_frame, write_frame, log  # noqa: E402

try:
    import queue as _queue
except Exception:  # pragma: no cover
    _queue = None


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
        self.models_root = _models_root()
        self.tts_dir = os.path.join(self.models_root, "speech_output", "MOSS-TTS-Nano-100M-ONNX")
        self.codec_dir = os.path.join(self.models_root, "speech_output", "MOSS-Audio-Tokenizer-Nano-ONNX")
        self.threads = int(os.environ.get("GARDEN_TTS_THREADS", "4") or 4)
        # 并发开关：GARDEN_TTS_LANES 默认 2（两套生成核），1 = 单套（旧行为）。
        self.lanes = max(1, min(2, int(os.environ.get("GARDEN_TTS_LANES", "2") or 2)))
        self.default_lane = int(os.environ.get("GARDEN_WORKER_LANE", "0") or 0)
        self._lock = threading.Lock()
        self._codec = None
        self._engines = {}          # lane -> MossTtsEngine
        self._lane_locks = {}       # lane -> threading.Lock（同一 lane 串行，不同 lane 并行）
        # 2026-12-18 评审 L4：共享 codec 的加载错误与单车道生成核的加载错误分开记。
        # 以前只有一个 self.load_error，任一车道加载失败都会把它写死，导致后续所有
        # _ensure_shared_codec 调用直接返回那个错误、另一条健康车道也永远拉不起来。
        self.codec_error = None
        self.codec_error_at = 0.0
        self.lane_errors = {}       # lane -> 最近一次加载失败原因

    # ── 加载 ────────────────────────────────────────────────────────────
    def _ensure_shared_codec(self):
        """加载唯一一份 Audio-Tokenizer（并发下两套生成核共用；短暂故障 5s 后允许重试恢复）。"""
        if self._codec is not None:
            return self._codec, None
        if self.codec_error is not None and (time.time() - self.codec_error_at) < 5.0:
            return None, self.codec_error
        self.codec_error = None
        try:
            from moss_tts_engine import MossCodec

            for d, what in ((self.tts_dir, "MOSS-TTS-Nano-100M-ONNX"), (self.codec_dir, "MOSS-Audio-Tokenizer-Nano-ONNX")):
                if not os.path.isdir(d):
                    raise FileNotFoundError(f"缺少权重目录 {what}：{d}")
            t0 = time.time()
            codec = MossCodec(self.codec_dir, threads=self.threads, log=log)
            self._codec = codec
            self.codec_error = None
            self.codec_error_at = 0.0
            log(f"shared codec ready in {time.time() - t0:.2f}s (models={self.models_root}, threads={self.threads})")
            return codec, None
        except Exception as e:
            self.codec_error = f"{type(e).__name__}: {e}"
            self.codec_error_at = time.time()
            log("codec load failed: " + traceback.format_exc())
            return None, self.codec_error

    def _ensure_engine(self, lane: int):
        """取（或建）某车道的生成核。lane 0 = 主套；lane 1 = 并发第二套。"""
        lane = 0 if self.lanes < 2 else max(0, min(1, lane))
        with self._lock:
            eng = self._engines.get(lane)
            if eng is not None:
                return eng, None
            codec, err = self._ensure_shared_codec()
            if codec is None:
                return None, err
            try:
                from moss_tts_engine import MossTtsEngine

                t0 = time.time()
                eng = MossTtsEngine(self.tts_dir, self.codec_dir, threads=self.threads, log=log, shared_codec=codec)
                self._engines[lane] = eng
                self._lane_locks.setdefault(lane, threading.Lock())
                self.lane_errors.pop(lane, None)
                log(f"gen-core lane {lane} ready in {time.time() - t0:.2f}s (threads={self.threads})")
                return eng, None
            except Exception as e:
                reason = f"{type(e).__name__}: {e}"
                self.lane_errors[lane] = reason
                log(f"gen-core lane {lane} load failed: " + traceback.format_exc())
                return None, reason

    def lane_lock(self, lane: int) -> threading.Lock:
        with self._lock:
            self._lane_locks.setdefault(lane, threading.Lock())
            return self._lane_locks[lane]

    def active_lanes(self):
        with self._lock:
            return sorted(self._engines.keys())

    # ── 请求处理 ────────────────────────────────────────────────────────
    def handle(self, header: dict, payload: bytes):
        """返回 (response_header: dict, response_payload: bytes)。"""
        job = header.get("jobId", "")
        op = header.get("op", "")
        base = {"v": 1, "jobId": job}
        if op == "ping":
            return {**base, "ok": True, "pong": True}, b""
        if op == "status":
            return {**base, "ok": True, "lanes": self.active_lanes(), "lanesAllowed": self.lanes}, b""
        if op != "synthesize":
            return {**base, "ok": False, "error": {"code": "unsupported_op", "message": f"不支持的 op：{op!r}"}}, b""
        text = (header.get("text") or "").strip()
        if not text:
            return {**base, "ok": False, "error": {"code": "bad_request", "message": "text 为空"}}, b""
        lane = header.get("lane")
        try:
            lane = int(lane) if lane is not None else self.default_lane
        except Exception:
            lane = self.default_lane
        eng, err = self._ensure_engine(lane)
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
            with self.lane_lock(lane):
                r = eng.synthesize(text, voice_path=voice_path, speed=speed, volume=volume,
                                   seed=int(seed) if seed is not None else None)
        except Exception as e:
            log("synthesize failed: " + traceback.format_exc())
            return {**base, "ok": False, "error": {"code": "synthesis_failed", "message": f"{type(e).__name__}: {e}"}}, b""
        wav = r["wav"]
        voice = r.get("voice") or {}
        if voice.get("fallback"):
            log("voice fallback: " + str(voice.get("reason") or ""))
        gen_diag = r.get("genDiag") or []
        # 2026-12-23（fish）：终止诊断一行日志（低开销）。stopReason=eos/max_frames/empty，
        # frames/maxFrames/firstFrameMs/elapsedMs/avgFrameMs + 进程工作集前后值。
        stop_reason = ",".join(str(g.get("stopReason")) for g in gen_diag) if gen_diag else "?"
        log(
            f"job={job} lane={lane} stop={stop_reason} frames={r.get('frames')} "
            f"maxFrames={gen_diag[0].get('maxFrames') if gen_diag else None} "
            f"elapsedMs={r.get('elapsedMs')} memMb={r.get('memStartMb')}->{r.get('memEndMb')} "
            f"durMs={r.get('durationMs')}"
        )
        return {
            **base,
            "ok": True,
            "chunks": [{"offset": 0, "len": len(wav), "durationMs": r["durationMs"]}],
            "sampleRate": r["sampleRate"],
            "channels": r["channels"],
            "frames": r["frames"],
            "voice": voice,
            "lane": lane,
            "elapsedMs": int(round((time.time() - t0) * 1000)),
            # 诊断字段（调用方不消费也不影响既有契约）
            "genDiag": gen_diag,
            "memStartMb": r.get("memStartMb"),
            "memEndMb": r.get("memEndMb"),
        }, wav


def main():
    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer
    write_lock = threading.Lock()
    worker = TtsWorker()
    # 2026-12-17：先在主线程完成 onnxruntime / numpy / sentencepiece 的 import，
    # 避免在工作线程里首次 import 时卡住（Windows 上重依赖的 import 在子线程里会阻塞）。
    try:
        import moss_tts_engine  # noqa: F401
    except Exception:
        log("pre-import moss_tts_engine failed: " + traceback.format_exc())
    lane_env = os.environ.get("GARDEN_WORKER_LANE", "0")
    log(f"speech_output worker started (pid={os.getpid()}, models_root={worker.models_root}, lane_env={lane_env}, lanes={worker.lanes})")

    def _warmup():
        try:
            eng, err = worker._ensure_engine(0)
            if eng is None:
                log(f"speech_output warmup failed: {err}")
        except Exception:
            log("speech_output warmup exception: " + traceback.format_exc())

    threading.Thread(target=_warmup, name="tts-warmup", daemon=True).start()

    def write_reply(header, payload):
        with write_lock:
            write_frame(stdout, header, payload)

    def run_job(header, payload):
        job = header.get("jobId", "")
        try:
            resp_header, resp_payload = worker.handle(header, payload)
        except Exception as e:
            log("unhandled: " + traceback.format_exc())
            resp_header = {"v": 1, "jobId": job, "ok": False, "error": {"code": "internal", "message": f"{type(e).__name__}: {e}"}}
            resp_payload = b""
        try:
            write_reply(resp_header, resp_payload)
        except Exception as e:
            log(f"write_frame fatal: {e}")

    # 主线程读帧；合成请求交给有界线程池执行，按 lane 锁并行，避免请求积压时无限建线程。
    # 单线程读 + 多线程写：stdout 由 write_lock 串行化，帧不会交错。
    max_workers = max(2, worker.lanes * 2)
    pool = concurrent.futures.ThreadPoolExecutor(max_workers=max_workers, thread_name_prefix="tts-lane")
    try:
        while True:
            try:
                header, payload = read_frame(stdin)
            except Exception as e:
                log(f"read_frame fatal: {e}")
                break
            if header is None:
                log("stdin EOF, exiting")
                break
            # ping / status 走同步（不占 lane 线程），保证探活快速返回。
            if header.get("op") in ("ping", "status"):
                run_job(header, payload)
                continue
            pool.submit(run_job, header, payload)
    finally:
        pool.shutdown(wait=False)


if __name__ == "__main__":
    main()
