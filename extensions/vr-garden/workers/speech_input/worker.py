#!/usr/bin/env python3
"""speech_input worker —— 录音 WAV → 转写 + 语音情绪 + 常驻受话人判定（纯 ONNX CPU 同进程）。

协议（stdin/stdout 帧，见 framing.py 与 console-garden/src/models/subprocess/framing.rs）：
  1. op="transcribe":
     请求头 {"v":1,"jobId":"speech_input-0","op":"transcribe","format":"wav","payloadBytes":N}
     载荷   = WAV 字节
     响应头 {"v":1,"jobId":"...","ok":true,"text":"...","emotion":{"label":"neutral","score":0.6}|null,
             "lang":"<|zh|>","senseVoiceEmotion":"<|NEUTRAL|>","asrMs":140,"emotionMs":80,"elapsedMs":230}
  2. op="resolve_addressee"（常驻 MiniRBT v12 ONNX INT8，0 torch，不另起第 4 个进程）:
     请求头 {"v":1,"jobId":"...","op":"resolve_addressee","text":"...",
             "members":[{"id":"fish","displayName":"大肥鱼"},...],
             "present":[...],"audible":[...],"gaze":"fish"|null,"recent":"codex"|null,"payloadBytes":0}
     响应头 {"v":1,"jobId":"...","ok":true,"targets":["fish"],
             "fallback":false,"reason":"minirbt_v11:direct(fish)","scores":{...},"ms":3,"elapsedMs":3}
  3. op="ping" / op="status"

权重目录动态发现（零硬编码，纯 ONNX）：
  GARDEN_MODELS_DIR/speech_input/
    sherpa-onnx-sense-voice-*          （model.int8.onnx + tokens.txt）
    emotion2vec_onnx/                  （emotion2vec_plus_base.onnx fp32 + labels.txt/tokens.txt）
    vad/silero_vad.onnx                （可选，缺了放行不丢话）
    minirbt_addressee_v11/              （model_int8.onnx + tokenizer.json + config.json，现为 v12.7 rbt6 权重；常驻开关 GARDEN_ADDRESSEE_ONNX=1|0，默认 1）
  未设 GARDEN_MODELS_DIR 时回退 <扩展根>/models。
线程数：GARDEN_ASR_THREADS（默认 4）。
"""

import concurrent.futures
import json
import os
import sys
import threading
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


def _env_flag(name: str, default: bool = True) -> bool:
    raw = os.environ.get(name)
    if raw is None or not raw.strip():
        return default
    return raw.strip().lower() not in ("0", "false", "no", "off")


def _find_sense_voice_dir(models_root: str) -> str | None:
    base = os.path.join(models_root, "speech_input")
    if not os.path.isdir(base):
        return None
    cands = []
    for name in sorted(os.listdir(base)):
        d = os.path.join(base, name)
        if name.startswith("sherpa-onnx-sense-voice") and os.path.isdir(d):
            cands.append(d)
    for d in cands:
        if os.path.isfile(os.path.join(d, "model.int8.onnx")) and os.path.isfile(os.path.join(d, "tokens.txt")):
            return d
        for fn in os.listdir(d):
            if fn.endswith(".onnx") and os.path.isfile(os.path.join(d, "tokens.txt")):
                return d
    return cands[0] if cands else None


def _find_emotion_dir(models_root: str) -> str | None:
    """优先找 emotion2vec_onnx / 含 emotion2vec_plus_base.onnx 的目录（纯 ONNX fp32）。"""
    base = os.path.join(models_root, "speech_input")
    if not os.path.isdir(base):
        return None
    preferred = os.path.join(base, "emotion2vec_onnx")
    if os.path.isdir(preferred):
        return preferred
    for name in sorted(os.listdir(base)):
        d = os.path.join(base, name)
        if not os.path.isdir(d):
            continue
        if os.path.isfile(os.path.join(d, "emotion2vec_plus_base.onnx")):
            return d
        if name.startswith("emotion2vec") and any(fn.endswith(".onnx") for fn in os.listdir(d)):
            return d
    return None


def _find_vad_model(models_root: str) -> str | None:
    """Silero VAD 模型：GARDEN_MODELS_DIR/speech_input/vad/silero_vad.onnx（可选，缺了放行给 ASR）。"""
    base = os.path.join(models_root, "speech_input")
    if not os.path.isdir(base):
        return None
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


def _find_addressee_dir(models_root: str) -> str | None:
    """受话人模型目录：优先 GARDEN_ADDRESSEE_MODEL_DIR（隔离验收指向 model_v12 用），
    否则 GARDEN_MODELS_DIR/speech_input/minirbt_addressee_v11（缺了安全降级回规则）。"""
    override = os.environ.get("GARDEN_ADDRESSEE_MODEL_DIR", "").strip()
    if override and os.path.isdir(override):
        return override
    base = os.path.join(models_root, "speech_input")
    if not os.path.isdir(base):
        return None
    preferred = os.path.join(base, "minirbt_addressee_v11")
    if os.path.isdir(preferred):
        return preferred
    return None


class AsrWorker:
    def __init__(self):
        self.engine = None
        self.load_error = None
        self.addressee = None
        self.addressee_error = None
        # 2026-12-21 正式切版：受话人常驻 ONNX 默认开启（v12.7 rbt6 已过三轮盲测 + 方案A复核）；
        # 仍保留 GARDEN_ADDRESSEE_ONNX=0 作为显式关闭开关。
        self.addressee_enabled = _env_flag("GARDEN_ADDRESSEE_ONNX", default=True)
        self.models_root = _models_root()
        self.threads = int(os.environ.get("GARDEN_ASR_THREADS", "4") or 4)
        self._load_lock = threading.Lock()
        self._addressee_load_lock = threading.Lock()
        self._addressee_loaded = False
        self._addressee_retry_after = 0.0
        self._addressee_fail_count = 0

    def _ensure_engine(self):
        with self._load_lock:
            if self.engine is not None:
                return self.engine, None
            if self.load_error is not None:
                return None, self.load_error
            try:
                from asr_engine import SpeechInputEngine

                asr_dir = _find_sense_voice_dir(self.models_root)
                emo_dir = _find_emotion_dir(self.models_root)
                if asr_dir is None:
                    raise FileNotFoundError(
                        f"在 {os.path.join(self.models_root, 'speech_input')} 下找不到 sherpa-onnx-sense-voice-* 权重"
                    )
                log(f"SenseVoice dir={asr_dir}; emotion2vec onnx dir={emo_dir}")
                t0 = time.time()
                eng = SpeechInputEngine(
                    asr_dir,
                    emo_dir,
                    threads=self.threads,
                    log=log,
                    vad_model=_find_vad_model(self.models_root),
                )
                if eng.recognizer is None:
                    raise RuntimeError(f"SenseVoice 初始化失败：{eng.asr_error}")
                self.engine = eng
                log(
                    f"engine ready in {time.time() - t0:.2f}s "
                    f"(threads={self.threads}, emo={'on' if eng.emo_model is not None else 'off'}, "
                    f"vad={'on' if eng.vad is not None else 'off/放行'})"
                )
                return eng, None
            except Exception as e:
                self.load_error = f"{type(e).__name__}: {e}"
                log("engine load failed: " + traceback.format_exc())
                return None, self.load_error

    def _ensure_addressee(self):
        with self._addressee_load_lock:
            if self._addressee_loaded:
                return self.addressee, self.addressee_error
            if not self.addressee_enabled:
                # 显式关闭是终态，才锁定 _addressee_loaded。
                self._addressee_loaded = True
                self.addressee_error = "GARDEN_ADDRESSEE_ONNX=0（已关闭）"
                log("受话人模型已由 GARDEN_ADDRESSEE_ONNX=0 关闭")
                return None, self.addressee_error
            now = time.monotonic()
            if now < self._addressee_retry_after:
                return None, self.addressee_error
            addr_dir = _find_addressee_dir(self.models_root)
            if not addr_dir:
                # 2026-12-21 审查 L5：加载失败不锁定，带指数退避重试（防模型长期缺失刷日志与重复 I/O）。
                self._addressee_fail_count += 1
                backoff = min(60.0, 2.0 * (2 ** min(self._addressee_fail_count - 1, 5)))
                self._addressee_retry_after = now + backoff
                self.addressee_error = f"未找到 minirbt_addressee_v11 目录（{os.path.join(self.models_root, 'speech_input', 'minirbt_addressee_v11')}）"
                log(f"受话人模型目录缺失（安全降级回规则，{backoff:.0f}s 后重试）: " + self.addressee_error)
                return None, self.addressee_error
            try:
                from addressee_engine import AddresseeEngine

                ae = AddresseeEngine(addr_dir, threads=self.threads, log=log)
                if ae.ready:
                    self.addressee = ae
                    self.addressee_error = None
                    self._addressee_loaded = True
                    self._addressee_fail_count = 0
                    self._addressee_retry_after = 0.0
                else:
                    self.addressee = None
                    self._addressee_fail_count += 1
                    backoff = min(60.0, 2.0 * (2 ** min(self._addressee_fail_count - 1, 5)))
                    self._addressee_retry_after = now + backoff
                    self.addressee_error = ae.error
                    log(f"受话人模型加载未就绪（{backoff:.0f}s 后重试）: " + str(self.addressee_error))
                return self.addressee, self.addressee_error
            except Exception as e:
                self.addressee = None
                self._addressee_fail_count += 1
                backoff = min(60.0, 2.0 * (2 ** min(self._addressee_fail_count - 1, 5)))
                self._addressee_retry_after = now + backoff
                self.addressee_error = f"{type(e).__name__}: {e}"
                log(f"受话人模型加载异常（{backoff:.0f}s 后重试）: " + traceback.format_exc())
                return None, self.addressee_error

    def warmup_resident(self):
        """随 speech_input 进程启动即后台常驻预热（不阻塞 ping 探活，免首次对话冷启动）。"""
        self._ensure_engine()
        self._ensure_addressee()

    def handle(self, header: dict, payload: bytes):
        job = header.get("jobId", "")
        op = header.get("op", "")
        base = {"v": 1, "jobId": job}
        if op == "ping":
            return {**base, "ok": True, "pong": True}, b""
        if op == "status":
            return {
                **base,
                "ok": True,
                "asrReady": self.engine is not None and self.engine.recognizer is not None,
                "emotionReady": self.engine is not None and self.engine.emo_model is not None,
                "vadReady": self.engine is not None and self.engine.vad is not None,
                "addresseeEnabled": self.addressee_enabled,
                "addresseeReady": self.addressee is not None and self.addressee.ready,
                "addresseeError": self.addressee_error,
            }, b""
        if op == "resolve_addressee":
            ae, err = self._ensure_addressee()
            if ae is None:
                return {
                    **base,
                    "ok": False,
                    "error": {"code": "addressee_unavailable", "message": err or "受话人模型不可用"},
                }, b""
            try:
                res = ae.resolve(header)
                out = {
                    **base,
                    "ok": True,
                    "targets": list(res["targets"]),
                    "fallback": False,
                    "reason": res["reason"],
                    "scores": res["scores"],
                    "ms": res["ms"],
                    "elapsedMs": res["ms"],
                }
                # v12 模块 B：纠偏后的 prefix 与变更明细（仅开启 GARDEN_ADDRESSEE_V12 时返回，便于排障）
                if res.get("normalizedPrefix") is not None:
                    out["normalizedPrefix"] = res["normalizedPrefix"]
                    out["normalizedChanges"] = res.get("normalizedChanges") or []
                return out, b""
            except Exception as e:
                log("resolve_addressee failed: " + traceback.format_exc())
                return {
                    **base,
                    "ok": False,
                    "error": {"code": "addressee_failed", "message": f"{type(e).__name__}: {e}"},
                }, b""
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
        vad_info = eng.vad_check(mono)
        if not vad_info.get("hasSpeech", True):
            log(
                f"VAD skip: speechSec={vad_info.get('speechSec')} totalSec={vad_info.get('totalSec')} "
                f"segments={vad_info.get('segments')} rms={vad_info.get('rms')} ms={vad_info.get('ms')}"
            )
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


def _preimport_heavy_libs() -> None:
    """主线程预导入重库，避免工作线程首次 import 阻塞。

    2026-12-23 实测（隔离帧协议直连）：GARDEN_SPEECH_INPUT_LAZY=1 跳过启动预热线程时，
    首位 transcribe 在 asr-infer 子线程里首次 import numpy._core.multiarray 卡死（faulthandler
    栈停在 importlib create_module）；主线程先 import 后同一条 lazy 请求 2.4s 成功。
    与 speech_output/worker.py 主线程预导入 moss_tts_engine 同款做法；失败不阻断（真实
    加载时还会再报一次并由 _ensure_engine 记录原因）。
    """
    for name in ("numpy", "onnxruntime", "sherpa_onnx", "soundfile"):
        try:
            __import__(name)
        except Exception as e:  # noqa: BLE001
            log(f"pre-import {name} failed: {type(e).__name__}: {e}")


def main():
    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer
    write_lock = threading.Lock()
    worker = AsrWorker()
    # 2026-12-23：主线程先 import 重库（同 speech_output 做法），防 lazy/预热线程里首次 import 卡住。
    _preimport_heavy_libs()
    log(
        f"speech_input worker started (pid={os.getpid()}, models_root={worker.models_root}, "
        f"addressee_onnx={worker.addressee_enabled})"
    )
    # 随启动后台预热常驻（不阻塞 ping；单测可通过 GARDEN_SPEECH_INPUT_LAZY=1 跳过自动预热）
    if not _env_flag("GARDEN_SPEECH_INPUT_LAZY", default=False):
        threading.Thread(target=worker.warmup_resident, daemon=True).start()

    def write_reply(resp_header, resp_payload):
        with write_lock:
            write_frame(stdout, resp_header, resp_payload)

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

    # 分池并发：ping/status 同步直回，resolve_addressee 与 transcribe 分离执行，避免慢 ASR 阻塞探活或受话人判定
    asr_pool = concurrent.futures.ThreadPoolExecutor(max_workers=1, thread_name_prefix="asr-infer")
    addr_pool = concurrent.futures.ThreadPoolExecutor(max_workers=2, thread_name_prefix="addr-infer")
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
            op = header.get("op", "")
            if op in ("ping", "status"):
                run_job(header, payload)
            elif op == "resolve_addressee":
                addr_pool.submit(run_job, header, payload)
            else:
                asr_pool.submit(run_job, header, payload)
    finally:
        asr_pool.shutdown(wait=False)
        addr_pool.shutdown(wait=False)


if __name__ == "__main__":
    main()
