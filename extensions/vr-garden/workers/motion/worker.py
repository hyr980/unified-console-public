#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""motion worker —— 文本提示词 → ARDY Mini 纯 ONNX（单进程多车道）→ Core27 BVH。

协议（stdin/stdout 帧，与 console-garden/src/models/subprocess/framing.rs 对齐）：
  请求头 {"v":1,"jobId":"l0-motion-0","op":"generate_motion","prompt":"A person waves...",
          "posture":"standing|sitting|walking","lane":0,"durationSec":4.0,"activeSlots":1}
  请求载荷 = 空
  响应头 {"v":1,"jobId":"...","ok":true,"assetId":"ardy-core27-...",
          "sourceSkeleton":"ardy_core27","format":"bvh","formatVersion":1,
          "frames":80,"frameTimeSec":0.05,"fps":20.0,"durationMs":4000,"lane":0}
  响应载荷 = Core27 BVH 文本（UTF-8 bytes）
  另支持 op:"ping"（回 pong）与 op:"status"（回引擎、车道与执行器信息）。

并发模式：
  - 单进程承载 1~2 条车道（GARDEN_MOTION_LANES，默认 1，最大 2）；
  - 共享一份 text_encoder.onnx（CPU），每条车道各自持有独立 denoiser.onnx + decoder.onnx（优先 CUDA，失败回退 CPU）；
  - stdin 读帧后按逻辑 lane 投递到线程池并发执行，stdout 写帧经 write_lock 串行化，避免帧交错。

环境变量：
  GARDEN_MODELS_DIR       默认 <扩展根>/models，读取 motion/ARDY-mini/
  GARDEN_MOTION_LANES     默认 1（可设 2，单进程双车道并发）
  GARDEN_MOTION_FRAMES    默认 80（20 FPS 下 4.0s；可通过请求头 frames / durationSec 覆盖）
  GARDEN_MOTION_DEVICE    auto | cuda | cpu（默认 auto，优先 CUDAExecutionProvider）
  GARDEN_MOTION_THREADS   CPU 线程数（默认 4）
  GARDEN_MOTION_DRY_RUN=1 干跑：不加载权重，返回静止合法 Core27 BVH（仅验协议）
"""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
import sys
import threading
import time
import traceback

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from ardy_engine import ArdyEngine, build_dry_run_core27_bvh  # noqa: E402


try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace", line_buffering=True)
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    sys.stdin.reconfigure(encoding="utf-8", errors="strict")
except Exception:  # noqa: BLE001
    pass

_MAX_PAYLOAD = 64 * 1024 * 1024
_LOG_LOCK = threading.Lock()
_WRITE_LOCK = threading.Lock()


def log(msg: str) -> None:
    with _LOG_LOCK:
        try:
            sys.stderr.write("[motion] " + str(msg) + "\n")
            sys.stderr.flush()
        except Exception:  # noqa: BLE001
            pass


def _models_root() -> str:
    env = os.environ.get("GARDEN_MODELS_DIR")
    if env:
        return os.path.abspath(env)
    here = os.path.dirname(os.path.abspath(__file__))
    ext_root = os.path.dirname(os.path.dirname(here))
    return os.path.join(ext_root, "models")


def read_frame(stream):
    line = stream.readline()
    if not line:
        return None
    try:
        header = json.loads(line.decode("utf-8"))
    except Exception as e:  # noqa: BLE001
        raise ValueError(f"帧头不是合法 JSON：{e}") from e
    if not isinstance(header, dict):
        raise ValueError("帧头不是 JSON 对象")
    n = header.get("payloadBytes") or 0
    if not isinstance(n, int) or n < 0 or n > _MAX_PAYLOAD:
        raise ValueError(f"payloadBytes 非法：{n!r}")
    payload = b""
    if n:
        payload = stream.read(n)
        if len(payload) != n:
            raise ValueError(f"载荷声明 {n} 字节，实际只读到 {len(payload)}")
    return header, payload


def write_frame(stream, header: dict, payload: bytes = b"") -> None:
    h = dict(header)
    h["payloadBytes"] = len(payload)
    line = json.dumps(h, ensure_ascii=False, separators=(",", ":")).encode("utf-8") + b"\n"
    with _WRITE_LOCK:
        stream.write(line)
        if payload:
            stream.write(payload)
        stream.flush()


def _error_header(job_id: str, code: str, message: str) -> dict:
    return {"v": 1, "jobId": job_id, "ok": False, "error": {"code": code, "message": message}}


def _motion_header(job_id: str, bvh_bytes: bytes, frames: int, fps: float, lane: int) -> dict:
    digest = hashlib.sha1(bvh_bytes).hexdigest()[:12]
    frame_time = 1.0 / max(1.0, float(fps))
    duration_ms = int(round(frames * frame_time * 1000.0))
    return {
        "v": 1,
        "jobId": job_id,
        "ok": True,
        "assetId": f"ardy-core27-{digest}",
        "sourceSkeleton": "ardy_core27",
        "format": "bvh",
        "formatVersion": 1,
        "frames": int(frames),
        "frameTimeSec": round(frame_time, 6),
        "fps": float(fps),
        "durationMs": duration_ms,
        "lane": int(lane),
    }


def _resolve_target_frames(header: dict, default_frames: int, fps: float) -> int:
    raw_frames = header.get("frames")
    if isinstance(raw_frames, (int, float)) and raw_frames > 0:
        return int(raw_frames)
    raw_dur = header.get("durationSec")
    if isinstance(raw_dur, (int, float)) and raw_dur > 0:
        return max(4, int(round(float(raw_dur) * fps)))
    return default_frames


def main() -> int:
    dry = os.environ.get("GARDEN_MOTION_DRY_RUN", "").strip() in ("1", "true", "TRUE", "yes")
    lanes_count = max(1, min(2, int(os.environ.get("GARDEN_MOTION_LANES", "1") or "1")))
    default_frames = max(4, int(os.environ.get("GARDEN_MOTION_FRAMES", "80") or "80"))
    device = os.environ.get("GARDEN_MOTION_DEVICE", "auto")
    threads = max(1, int(os.environ.get("GARDEN_MOTION_THREADS", "4") or "4"))

    engine: ArdyEngine | None = None
    if dry:
        summary = {"engine": "ardy-mini-dry-run", "skeleton": "cskel27", "fps": 20.0, "lanes": lanes_count}
        log(f"dry-run 模式就绪（lanes={lanes_count}）")
    else:
        model_dir = os.path.join(_models_root(), "motion", "ARDY-mini")
        try:
            engine = ArdyEngine(
                model_dir=model_dir,
                lanes=lanes_count,
                device=device,
                cpu_threads=threads,
                log=log,
            )
            summary = engine.summary()
            log(f"ARDY Mini 就绪：{json.dumps(summary, ensure_ascii=False)}")
        except Exception as e:  # noqa: BLE001
            log(f"ARDY Mini 加载失败：{type(e).__name__}: {e}")
            log(traceback.format_exc()[-2000:])
            return 3

    stdin = sys.stdin.buffer
    stdout = sys.stdout.buffer
    pool = ThreadPoolExecutor(max_workers=lanes_count, thread_name_prefix="ardy-lane")

    def handle_generate(header: dict) -> None:
        job_id = header.get("jobId") or ""
        prompt = header.get("prompt") or ""
        posture = header.get("posture") or "standing"
        raw_lane = header.get("lane", 0)
        try:
            lane_id = int(raw_lane) % lanes_count
        except Exception:  # noqa: BLE001
            lane_id = 0

        t0 = time.time()
        try:
            if not prompt.strip():
                raise ValueError("动作提示词为空")
            fps = engine.fps if engine is not None else 20.0
            target_frames = _resolve_target_frames(header, default_frames, fps)
            seed = header.get("seed")
            cfg_w = header.get("cfgWeight")
            if dry or engine is None:
                bvh_bytes = build_dry_run_core27_bvh(frames=target_frames, fps=fps)
                timings = {"dryRun": True, "frames": target_frames, "fps": fps, "lane": lane_id}
            else:
                bvh_bytes, timings = engine.generate(
                    prompt=prompt,
                    posture=posture,
                    lane_id=lane_id,
                    target_frames=target_frames,
                    seed=seed if isinstance(seed, int) else None,
                    cfg_weight=float(cfg_w) if isinstance(cfg_w, (int, float)) else None,
                )
            resp = _motion_header(job_id, bvh_bytes, timings["frames"], timings["fps"], lane_id)
            log(f"job={job_id} lane={lane_id} ok bytes={len(bvh_bytes)} timings={json.dumps(timings)}")
            write_frame(stdout, resp, bvh_bytes)
        except Exception as e:  # noqa: BLE001
            detail = f"{type(e).__name__}: {e}"
            log(f"job={job_id} lane={lane_id} 失败：{detail}")
            log(traceback.format_exc()[-1500:])
            write_frame(stdout, _error_header(job_id, "ardy_failed", detail))
        else:
            log(f"job={job_id} 完成（{round(time.time() - t0, 2)}s）")

    served = 0
    try:
        while True:
            try:
                frame = read_frame(stdin)
            except Exception as e:  # noqa: BLE001
                log(f"协议错误，退出：{e}")
                return 2
            if frame is None:
                log(f"stdin EOF，等待在飞任务后退出（已收 {served} 个请求）")
                return 0
            header, _payload = frame
            job_id = header.get("jobId") or ""
            op = header.get("op") or ""
            base = {"v": 1, "jobId": job_id}
            if op == "ping":
                write_frame(stdout, {**base, "ok": True, "pong": True, "lanes": lanes_count})
                served += 1
                continue
            if op == "status":
                write_frame(stdout, {**base, "ok": True, "lanes": lanes_count, "dryRun": dry, "summary": summary})
                served += 1
                continue
            if op != "generate_motion":
                write_frame(
                    stdout,
                    _error_header(job_id, "unsupported_op", f"motion worker 只支持 generate_motion/ping/status，收到 {op!r}"),
                )
                served += 1
                continue
            served += 1
            # Rust supplies a snapshot of the console switch on each request.
            # Drain before resizing so in-flight jobs keep their original lane.
            requested = header.get("activeSlots", lanes_count)
            if type(requested) is not int or requested not in (1, 2):
                write_frame(stdout, _error_header(job_id, "invalid_slots", "activeSlots must be 1 or 2"))
                continue
            if requested != lanes_count:
                pool.shutdown(wait=True)
                try:
                    if engine is not None:
                        engine.resize_lanes(requested)
                        summary = engine.summary()
                    else:
                        summary["lanes"] = requested
                    lanes_count = requested
                except Exception as exc:
                    write_frame(stdout, _error_header(job_id, "resize_failed", str(exc)))
                    continue
                finally:
                    pool = ThreadPoolExecutor(max_workers=lanes_count, thread_name_prefix="ardy-lane")
            pool.submit(handle_generate, header)
    except BrokenPipeError:
        log("stdout 管道已断，退出")
        return 0
    finally:
        pool.shutdown(wait=True)


if __name__ == "__main__":
    sys.exit(main())
