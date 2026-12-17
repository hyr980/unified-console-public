#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""motion worker —— 文本提示词 → Kimodo-SOMA 30 步扩散 → SOMA77 BVH（动作包字节）。

2026-12-17 新增（从旧 pc-console/workers/kimodo_motion_adapter.py 的核心逻辑迁到
vr-garden 现行环境，去掉了旧 stub / 重定向依赖）。

协议（stdin/stdout 帧，与 console-garden/src/models/subprocess/framing.rs 对齐）：
  请求头 {"v":1,"jobId":"l0-motion-0","op":"generate_motion","prompt":"...",
          "posture":"standing|sitting|walking","lane":0}
  请求载荷 = 空
  响应头 {"v":1,"jobId":"...","ok":true,"assetId":"kimodo-soma77-...",
          "sourceSkeleton":"somaskel77_standard_tpose","format":"bvh","formatVersion":1,
          "frames":N,"frameTimeSec":..,"fps":30,"durationMs":..,"lane":0}
  响应载荷 = BVH 文本（UTF-8 bytes）
  另支持 op:"ping"（回 pong）与 op:"status"（回已加载信息 / 车道 / 设备）。

并发模式（2026-12-17）：
  - 两套「生成核」= 两个 motion worker 进程（各加载一份 Kimodo 扩散主干，GPU 1.08GB 级），
    由 console-garden 的 SubprocessAdapter 按 lane=0/1 各拉一个（GARDEN_WORKER_LANE）。
  - 「编码器」= 一份共享的 Llama-3-LLM2Vec-8B-Kimodo-TextEncoder Q4_K_M llama-server（CPU，0 显存），
    由本 worker 的主进程（GARDEN_WORKER_LANE=0）在首次需要时懒起；lane=1 的 worker 只做客户端
    连它，绝不自己再起第二份。两边都通过 HTTP POST /embeddings（原生端点，不是 /v1/embeddings）。
  - 若已有外部 llama-server 在跑（GARDEN_Q4_ENDPOINT 可连上），直接复用，不另起。

环境变量（零硬编码本机路径）：
  GARDEN_MODELS_DIR   默认 <扩展根>/models。需要其中：
                        motion/Kimodo-SOMA-RP-v1.2/{config.yaml,model.safetensors,stats/...}
                        motion/Llama-3-LLM2Vec-8B-Kimodo-TextEncoder-Q4_K_M.gguf
                        motion/llama-cpu/llama-server.exe
  GARDEN_KIMODO_REPO  默认 D:\\AI\\kimodo-bench\\repo（kimodo 包源码；可在配置里改）
  GARDEN_KIMODO_STEPS 默认 30    扩散步数
  GARDEN_KIMODO_FRAMES 默认 60   帧数（30fps → 2s）
  GARDEN_KIMODO_CUDA  默认 cuda:0
  GARDEN_Q4_ENDPOINT  可选：已存在的共享 Q4 llama-server 地址（如 http://127.0.0.1:18080）
  GARDEN_Q4_PORT      默认 18080（本 worker 自己在 lane=0 起 llama-server 时的端口）
  GARDEN_WORKER_LANE  由 console-garden 注入：本进程是第几套（0/1）
  GARDEN_MOTION_DRY_RUN=1  不加载任何模型，回一份静止的合法 SOMA77 BVH（零 GPU，仅验协议）
  GARDEN_KIMODO_PYTHON 可选：跑 Kimodo 的 Python 解释器（默认 D:\\AI\\kimodo-bench\\.venv\\Scripts\\python.exe）

日志走 stderr；stdout 只写协议帧（帧头 + 载荷）。
"""

from __future__ import annotations

import json
import math
import os
import subprocess
import sys
import threading
import time
import traceback
import urllib.error
import urllib.request


# ── stdio：一律 UTF-8，stdout 只走协议帧 ───────────────────────────────
try:
    sys.stdout.reconfigure(encoding="utf-8", errors="replace", line_buffering=True)
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    sys.stdin.reconfigure(encoding="utf-8", errors="strict")
except Exception:  # noqa: BLE001
    pass

_MAX_PAYLOAD = 64 * 1024 * 1024
_LOG_LOCK = threading.Lock()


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


# ── 帧协议 ──────────────────────────────────────────────────────────────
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
    stream.write(line)
    if payload:
        stream.write(payload)
    stream.flush()


# ── BVH 自检（与旧 worker.read_bvh_meta 同口径，精简版）─────────────────
def read_bvh_meta(data: bytes):
    """校验并提取 BVH 元信息。返回 (meta, None) 或 (None, 错误原因)。"""
    try:
        text = data.decode("utf-8", errors="strict")
    except UnicodeDecodeError:
        return None, "BVH 不是 UTF-8 文本"
    lines = text.splitlines()
    frames = None
    frame_time = None
    motion_at = None
    for i, raw in enumerate(lines):
        s = raw.strip()
        if s == "MOTION":
            motion_at = i
            continue
        if motion_at is not None:
            if s.startswith("Frames:"):
                frames = int(s.split(":", 1)[1].strip())
            elif s.startswith("Frame Time:"):
                frame_time = float(s.split(":", 1)[1].strip())
                break
    if motion_at is None:
        return None, "BVH 缺 MOTION 段"
    if frames is None or frame_time is None:
        return None, "BVH 缺 Frames 或 Frame Time"
    if frames <= 0:
        return None, "Frames 必须为正整数，实得 %d" % frames
    if not (frame_time > 0) or math.isinf(frame_time) or math.isnan(frame_time):
        return None, "Frame Time 必须为正数，实得 %r" % frame_time
    data_lines = [ln for ln in lines[motion_at + 1 :] if ln.strip()]
    actual_frames = len(data_lines) - 2
    if actual_frames != frames:
        return None, "声明 %d 帧，实际有 %d 行帧数据" % (frames, actual_frames)
    widths = set()
    for ln in data_lines[2:]:
        widths.add(len(ln.split()))
    if len(widths) > 1:
        return None, "各帧数值个数不一致：%s" % sorted(widths)
    if not widths:
        return None, "没有帧数据"
    for row_no, ln in enumerate(data_lines[2:]):
        for col, tok in enumerate(ln.split()):
            try:
                v = float(tok)
            except ValueError:
                return None, "第 %d 帧第 %d 个数值不是数字：%r" % (row_no + 1, col + 1, tok)
            if math.isnan(v) or math.isinf(v):
                return None, "第 %d 帧第 %d 个数值不是有限数：%r" % (row_no + 1, col + 1, tok)
    joint_count = sum(1 for ln in lines[:motion_at] if ln.strip().startswith("JOINT "))
    root_count = sum(1 for ln in lines[:motion_at] if ln.strip().startswith("ROOT "))
    channel_count = 0
    for ln in lines[:motion_at]:
        s = ln.strip()
        if s.startswith("CHANNELS "):
            try:
                channel_count += int(s.split()[1])
            except (IndexError, ValueError):
                return None, "CHANNELS 行无法解析：%r" % s
    frame_width = next(iter(widths))
    if channel_count and frame_width != channel_count:
        return None, "每帧 %d 个数值，但 CHANNELS 共声明 %d 个" % (frame_width, channel_count)
    return {
        "frames": frames,
        "frameTimeSec": frame_time,
        "fps": round(1.0 / frame_time, 6),
        "durationMs": int(round(frames * frame_time * 1000)),
        "jointCount": joint_count,
        "rootCount": root_count,
        "channelCount": channel_count,
        "frameWidth": frame_width,
    }, None


# ── 共享 Q4 文本编码器客户端 ────────────────────────────────────────────
class SharedQ4TextEncoder:
    """从共享 llama-server 取 embedding（只当客户端，不启动服务）。

    响应格式：POST /embeddings {"content": "..."} → [{"index":0,"embedding":[[...4096...]]}]
    顶层是数组，embedding 在 --pooling none 下再包一层，取 [0]。
    Kimodo 的 text_encoder 调用约定：__call__(texts) → (tensor[B,1,D], [1,1,...])。
    """

    VALID_TOKENS = 1

    def __init__(self, endpoint: str, timeout_s: float = 120.0):
        self.endpoint = endpoint.rstrip("/")
        self.timeout_s = timeout_s
        self._cache = {}

    def health(self) -> dict:
        try:
            req = urllib.request.Request(self.endpoint + "/health")
            with urllib.request.urlopen(req, timeout=5) as r:
                body = json.loads(r.read().decode("utf-8"))
            return {"ok": body.get("status") == "ok", **body}
        except Exception as e:  # noqa: BLE001
            return {"ok": False, "error": f"{type(e).__name__}: {e}"}

    def _encode_one(self, text: str) -> list:
        payload = json.dumps({"content": text}).encode("utf-8")
        req = urllib.request.Request(
            self.endpoint + "/embeddings",
            data=payload,
            headers={"content-type": "application/json"},
            method="POST",
        )
        try:
            with urllib.request.urlopen(req, timeout=self.timeout_s) as r:
                body = json.loads(r.read().decode("utf-8"))
        except urllib.error.HTTPError as e:
            detail = ""
            try:
                detail = e.read().decode("utf-8", "replace")[:300]
            except Exception:  # noqa: BLE001
                pass
            raise RuntimeError(f"共享 Q4 编码失败（HTTP {e.code}）：{detail or e.reason}") from e
        if isinstance(body, list):
            if not body:
                raise RuntimeError("共享 Q4 响应的空数组")
            body = body[0]
        emb = body.get("embedding") if isinstance(body, dict) else None
        if emb is None:
            raise RuntimeError(f"共享 Q4 响应里没有 embedding 字段；顶层键 {list(body) if isinstance(body, dict) else type(body)}")
        if emb and isinstance(emb[0], list):
            emb = emb[0]
        return emb

    def __call__(self, texts):
        import torch

        items = [texts] if isinstance(texts, str) else list(texts)
        vecs = []
        for t in items:
            if t not in self._cache:
                self._cache[t] = self._encode_one(t)
            vecs.append(self._cache[t])
        dims = {len(v) for v in vecs}
        if len(dims) != 1:
            raise RuntimeError(f"共享 Q4 对同批句子回了不同维度：{sorted(dims)}")
        feat = torch.tensor(vecs, dtype=torch.float32).unsqueeze(1)  # [B, 1, D]
        return feat, [self.VALID_TOKENS for _ in items]


# ── 共享 Q4 服务的管理（lane=0 懒起；lane=1 只连不复起）─────────────────
class SharedEncoderHost:
    """管理本进程懒起的 llama-server（仅 lane=0 负责起；lane>=1 只等待/连接）。"""

    def __init__(self, endpoint: str, exe: str, gguf: str, port: int, log=log):
        self.endpoint = endpoint.rstrip("/")
        self.exe = exe
        self.gguf = gguf
        self.port = port
        self.log = log
        self.proc = None
        self.lock = threading.Lock()

    def probe(self) -> bool:
        return SharedQ4TextEncoder(self.endpoint, timeout_s=5).health().get("ok", False)

    def ensure(self, lane: int, wait_s: float = 180.0) -> bool:
        """确保 endpoint 可用。lane=0 可以在不可用时拉起 llama-server；其它 lane 只等。"""
        with self.lock:
            if self.probe():
                return True
            if lane == 0 and self.proc is None:
                if not (os.path.isfile(self.exe) and os.path.isfile(self.gguf)):
                    self.log(f"缺少共享编码器可执行或权重：{self.exe} / {self.gguf}")
                    return False
                args = [
                    self.exe, "-m", self.gguf, "-ngl", "0", "--embedding", "--pooling", "none",
                    "--embd-normalize", "-1", "-c", "256", "-t", "8", "-tb", "8",
                    "--host", "127.0.0.1", "--port", str(self.port),
                ]
                out_path = os.path.join(os.environ.get("TEMP", "."), f"garden-q4-{self.port}.log")
                self.log(f"启动共享 Q4 llama-server（仅此一份）：port={self.port} log={out_path}")
                try:
                    self.proc = subprocess.Popen(
                        args, stdout=open(out_path, "wb"), stderr=subprocess.STDOUT,
                        stdin=subprocess.DEVNULL,
                    )
                except Exception as e:  # noqa: BLE001
                    self.log(f"启动 llama-server 失败：{e}")
                    self.proc = None
                    return False
            # 等它 ready
            t0 = time.time()
            while time.time() - t0 < wait_s:
                if self.probe():
                    return True
                if self.proc is not None and self.proc.poll() is not None:
                    self.log(f"llama-server 进程退出（code={self.proc.returncode}）")
                    self.proc = None
                    return False
                time.sleep(0.5)
            self.log(f"等共享 Q4 就绪超时（{wait_s}s）")
            return False

    def stop(self) -> None:
        with self.lock:
            if self.proc is not None:
                try:
                    self.proc.terminate()
                    self.proc.wait(timeout=5)
                except Exception:  # noqa: BLE001
                    try:
                        self.proc.kill()
                    except Exception:  # noqa: BLE001
                        pass
                self.proc = None


def _parent_alive(ppid: int) -> bool:
    """Windows：看父进程是否还活着（退出码 259 = STILL_ACTIVE）。非 Windows 直接返回 True。"""
    if os.name != "nt":
        return True
    try:
        import ctypes

        k = ctypes.windll.kernel32
        h = k.OpenProcess(0x1000, False, int(ppid))  # PROCESS_QUERY_LIMITED_INFORMATION
        if not h:
            return False
        try:
            ec = ctypes.c_uint32(0)
            if not k.GetExitCodeProcess(h, ctypes.byref(ec)):
                return False
            return ec.value == 259
        finally:
            k.CloseHandle(h)
    except Exception:  # noqa: BLE001
        return True


def start_parent_watchdog(enc_host: SharedEncoderHost, interval_s: float = 2.0) -> None:
    """守护线程：父进程（console-garden 拉起的本 worker）被强杀时，收掉我自己起的 llama-server。

    为什么需要：Rust 侧通道被丢弃时用 TerminateProcess 直接杀 worker（kill_on_drop），
    Python 的 finally 跑不到；而 llama-server 是 worker 的孙进程，会变成 4.4GB 内存的孤儿。
    """
    ppid = os.getppid()

    def loop():
        while True:
            time.sleep(interval_s)
            if not _parent_alive(ppid):
                log(f"父进程 {ppid} 已退出，收掉本 worker 起的共享 Q4 并退出")
                enc_host.stop()
                os._exit(0)

    t = threading.Thread(target=loop, daemon=True)
    t.start()


# ── Kimodo 主干 ─────────────────────────────────────────────────────────
class KimodoMotion:
    """装载扩散主干 + 跑一次生成 → 导出一份 SOMA77 BVH。"""

    def __init__(self, models_dir: str, repo: str, model_name: str, steps: int, frames: int,
                 samples: int, cuda: str, endpoint: str):
        self.models_dir = models_dir
        self.repo = repo
        self.model_name = model_name
        self.steps = steps
        self.frames = frames
        self.samples = samples
        self.cuda = cuda
        self.endpoint = endpoint
        self.model = None
        self.encoder = None

    def load(self) -> dict:
        import torch

        if self.repo not in sys.path:
            sys.path.insert(0, self.repo)
        os.environ.setdefault("CHECKPOINT_DIR", os.path.join(self.models_dir, "motion"))
        os.environ.setdefault("HF_HOME", os.path.join(os.environ.get("TEMP", "."), "garden-kimodo-hf"))
        # 共享 Q4：先探活（失败明确报错，绝不回退本地 NF4）
        self.encoder = SharedQ4TextEncoder(self.endpoint)
        h = self.encoder.health()
        if not h.get("ok"):
            raise RuntimeError(f"共享 Q4 编码器不可用（{self.endpoint}）：{h.get('error') or h}")
        from kimodo.model import load_model

        t0 = time.perf_counter()
        self.model = load_model(self.model_name, device=self.cuda, text_encoder=self.encoder)
        if torch.cuda.is_available():
            torch.cuda.synchronize()
        load_s = time.perf_counter() - t0
        try:
            alloc = round(torch.cuda.max_memory_allocated() / 1e6, 1) if torch.cuda.is_available() else 0.0
        except Exception:  # noqa: BLE001
            alloc = 0.0
        return {
            "model": self.model_name,
            "device": self.cuda,
            "endpoint": self.endpoint,
            "steps": self.steps,
            "frames": self.frames,
            "loadSec": round(load_s, 3),
            "fps": float(self.model.fps),
            "joints": int(self.model.output_skeleton.nbjoints),
            "allocMb": alloc,
        }

    def _alloc_mb(self) -> float:
        try:
            import torch

            if torch.cuda.is_available():
                return round(torch.cuda.max_memory_allocated() / 1e6, 1)
        except Exception:  # noqa: BLE001
            pass
        return 0.0

    def generate(self, prompt: str, posture: str) -> tuple:
        """跑一次扩散并导出 BVH。返回 (bvh_bytes, text, timings)。"""
        import torch

        from kimodo.exports.bvh import motion_to_bvh

        text = self._compose_prompt(prompt, posture)

        t_enc0 = time.perf_counter()
        self.encoder(text)
        t_enc1 = time.perf_counter()
        if torch.cuda.is_available():
            torch.cuda.reset_peak_memory_stats()
        t_diff0 = time.perf_counter()
        out = self.model(
            text,
            num_frames=self.frames,
            num_denoising_steps=self.steps,
            multi_prompt=False,
            num_samples=self.samples,
            post_processing=True,
            return_numpy=False,
            progress_bar=lambda it: it,
        )
        if torch.cuda.is_available():
            torch.cuda.synchronize()
        t_diff1 = time.perf_counter()
        peak_mb = 0.0
        if torch.cuda.is_available():
            peak_mb = round(torch.cuda.max_memory_allocated() / 1e6, 1)

        local_rot = out["local_rot_mats"]
        root_pos = out["root_positions"]
        if local_rot.dim() == 5:
            local_rot = local_rot[0]
        if root_pos.dim() == 3:
            root_pos = root_pos[0]

        t_exp0 = time.perf_counter()
        bvh_text = motion_to_bvh(
            local_rot,
            root_pos,
            skeleton=self.model.output_skeleton,
            fps=float(self.model.fps),
            standard_tpose=True,
        )
        payload = bvh_text.encode("utf-8")
        t_exp1 = time.perf_counter()

        timings = {
            "encodeMs": round((t_enc1 - t_enc0) * 1000.0, 1),
            "diffusionMs": round((t_diff1 - t_diff0) * 1000.0, 1),
            "exportMs": round((t_exp1 - t_exp0) * 1000.0, 1),
            "peakAllocMb": peak_mb,
        }
        return payload, text, timings

    @staticmethod
    def _compose_prompt(prompt: str, posture: str) -> str:
        base = (prompt or "").strip()
        if not base:
            raise ValueError("动作提示词为空")
        prefix = {
            "sitting": "A person sitting.",
            "walking": "A person walking.",
            "standing": "A person standing.",
        }.get((posture or "standing").strip().lower(), "A person standing.")
        text = f"{prefix} {base}"
        if not text.endswith((".", "!", "?")):
            text += "."
        return text


# ── dry-run 替身（零 GPU / 零权重，仅验协议与帧）────────────────────────
class DryRunMotion:
    def __init__(self, frames: int = 4, fps: float = 30.0):
        self.frames = frames
        self.fps = fps
        self.model = type("M", (), {"fps": fps})()

    def load(self) -> dict:
        return {"model": "dry-run", "device": "cpu", "steps": 0, "frames": self.frames, "fps": self.fps, "allocMb": 0.0}

    def _alloc_mb(self) -> float:
        return 0.0

    def generate(self, prompt: str, posture: str) -> tuple:
        # 最小合法 BVH：Root + 一个 JOINT，3 通道，静止。
        ft = 1.0 / self.fps
        lines = ["HIERARCHY", "ROOT Root", "{", "\tOFFSET 0.0 0.0 0.0", "\tCHANNELS 3 Zrotation Xrotation Yrotation", "\tJOINT Spine", "\t{", "\t\tOFFSET 0.0 10.0 0.0", "\t\tCHANNELS 3 Zrotation Xrotation Yrotation", "\t}", "}"]
        lines.append("MOTION")
        lines.append(f"Frames: {self.frames}")
        lines.append(f"Frame Time: {ft:.6f}")
        for _ in range(self.frames):
            lines.append("0.0 0.0 0.0 0.0 0.0 0.0")
        payload = ("\n".join(lines) + "\n").encode("utf-8")
        text = f"A person standing. {prompt.strip()}."
        return payload, text, {"encodeMs": 0.0, "diffusionMs": 0.0, "exportMs": 0.0, "peakAllocMb": 0.0}


def _motion_header(job_id: str, payload: bytes, prompt: str, fps_hint: float, lane: int) -> dict:
    meta, err = read_bvh_meta(payload)
    if meta is None:
        raise RuntimeError(f"导出的 BVH 自检没过（{err}）")
    duration_ms = int(round(meta["frames"] * meta["frameTimeSec"] * 1000))
    return {
        "v": 1,
        "jobId": job_id,
        "ok": True,
        "assetId": "kimodo-soma77-%s" % job_id.replace("-", "_"),
        "sourceSkeleton": "somaskel77_standard_tpose",
        "format": "bvh",
        "formatVersion": 1,
        "jointCount": meta["jointCount"],
        "rootCount": meta["rootCount"],
        "frames": meta["frames"],
        "frameTimeSec": meta["frameTimeSec"],
        "fps": meta["fps"],
        "durationMs": duration_ms,
        "prompt": prompt,
        "fpsHint": fps_hint,
        "lane": lane,
    }


def _error_header(job_id: str, code: str, message: str) -> dict:
    return {"v": 1, "jobId": job_id, "ok": False, "error": {"code": code, "message": message}}


def _env_int(name: str, default: int) -> int:
    try:
        return int(os.environ.get(name, str(default)) or default)
    except Exception:  # noqa: BLE001
        return default


def main() -> int:
    # 2026-12-17：混入依赖（kimodo/hydra 等）会往 sys.stdout print（如「CHECKPOINT_DIR is set to ...」）。
    # stdout 是协议通道，必须先把真正的 buffer 存下来，再把 sys.stdout 指到 stderr，别让杂音污染帧。
    raw_stdout = sys.stdout.buffer
    try:
        sys.stdout = sys.stderr
    except Exception:  # noqa: BLE001
        pass
    lane = _env_int("GARDEN_WORKER_LANE", 0)
    models_dir = _models_root()
    motion_models = os.path.join(models_dir, "motion")
    repo = os.environ.get("GARDEN_KIMODO_REPO") or r"D:\AI\kimodo-bench\repo"
    dry = os.environ.get("GARDEN_MOTION_DRY_RUN", "") == "1"
    steps = _env_int("GARDEN_KIMODO_STEPS", 30)
    frames = _env_int("GARDEN_KIMODO_FRAMES", 60)
    samples = _env_int("GARDEN_KIMODO_SAMPLES", 1)
    cuda = os.environ.get("GARDEN_KIMODO_CUDA", "cuda:0")
    model_name = os.environ.get("GARDEN_KIMODO_MODEL", "kimodo-soma-rp-v1.2")
    q4_port = _env_int("GARDEN_Q4_PORT", 18080)
    endpoint = os.environ.get("GARDEN_Q4_ENDPOINT") or f"http://127.0.0.1:{q4_port}"
    gguf = os.environ.get(
        "GARDEN_Q4_GGUF",
        os.path.join(motion_models, "Llama-3-LLM2Vec-8B-Kimodo-TextEncoder-Q4_K_M.gguf"),
    )
    llama_exe = os.environ.get("GARDEN_LLAMA_SERVER", os.path.join(motion_models, "llama-cpu", "llama-server.exe"))

    log(f"started pid={os.getpid()} lane={lane} dry={dry} repo={repo} models={models_dir} endpoint={endpoint}")

    enc_host = SharedEncoderHost(endpoint, llama_exe, gguf, q4_port)
    motion = None
    summary = None
    if not dry:
        # 非 dry-run 才需要看护共享 Q4 子进程（dry-run 不起 llama-server）。
        start_parent_watchdog(enc_host)

    if dry:
        motion = DryRunMotion(frames=max(2, min(frames, 8)), fps=30.0)
        summary = motion.load()
        log(f"dry-run ready: {summary}")
    else:
        # 共享 Q4 编码器：lane=0 负责拉起（若探测不到），lane>=1 只连
        if not enc_host.ensure(lane):
            log("共享 Q4 编码器不可用，退出（非零）")
            return 3
        try:
            motion = KimodoMotion(models_dir, repo, model_name, steps, frames, samples, cuda, endpoint)
            summary = motion.load()
            log("kimodo ready: " + json.dumps(summary, ensure_ascii=False))
        except Exception as e:  # noqa: BLE001
            log(f"加载失败：{type(e).__name__}: {e}")
            log(traceback.format_exc()[-2000:])
            enc_host.stop()
            return 3

    served = 0
    stdin = sys.stdin.buffer
    stdout = raw_stdout
    try:
        while True:
            try:
                frame = read_frame(stdin)
            except Exception as e:  # noqa: BLE001
                log(f"协议错误，退出：{e}")
                return 2
            if frame is None:
                log(f"stdin EOF，已服务 {served} 个请求，退出")
                return 0
            header, payload = frame
            job_id = header.get("jobId") or ""
            op = header.get("op") or ""
            base = {"v": 1, "jobId": job_id}
            if op == "ping":
                write_frame(stdout, {**base, "ok": True, "pong": True, "lane": lane})
                served += 1
                continue
            if op == "status":
                write_frame(stdout, {**base, "ok": True, "lane": lane, "dryRun": dry, "summary": summary})
                served += 1
                continue
            if op != "generate_motion":
                write_frame(stdout, _error_header(job_id, "unsupported_op", f"motion worker 只实现 generate_motion/ping/status，收到 {op!r}"))
                served += 1
                continue

            # 车道自检：请求头的 lane 与本进程实际车道不一致 → 拒收（路由错了）
            hl = header.get("lane")
            try:
                hl_int = int(hl) if hl is not None else lane
            except Exception:  # noqa: BLE001
                hl_int = lane
            if hl is not None and hl_int != lane:
                log(f"车道不符：请求 lane={hl}，本进程 lane={lane}，拒收 job={job_id}")
                write_frame(stdout, _error_header(job_id, "lane_mismatch", f"请求说 lane={hl}，本进程 GARDEN_WORKER_LANE={lane}"))
                served += 1
                continue

            prompt = header.get("prompt") or ""
            posture = header.get("posture") or "standing"
            t0 = time.time()
            try:
                if not prompt.strip():
                    raise ValueError("动作提示词为空")
                payload_out, text, timings = motion.generate(prompt, posture)
                resp = _motion_header(job_id, payload_out, text, float(getattr(motion.model, "fps", 30.0)), lane)
                log(f"job={job_id} lane={lane} ok bytes={len(payload_out)} timings={json.dumps(timings)}")
                write_frame(stdout, resp, payload_out)
            except Exception as e:  # noqa: BLE001
                detail = f"{type(e).__name__}: {e}"
                log(f"job={job_id} 失败：{detail}")
                log(traceback.format_exc()[-1500:])
                write_frame(stdout, _error_header(job_id, "kimodo_failed", detail))
            served += 1
            log(f"已响应 {served} 个请求（job={job_id}，{round(time.time() - t0, 2)}s）")
    except BrokenPipeError:
        log("stdout 管道已断，退出")
        return 0
    finally:
        try:
            enc_host.stop()
        except Exception:  # noqa: BLE001
            pass


if __name__ == "__main__":
    sys.exit(main())
