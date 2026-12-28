"""ARDY Mini 纯 ONNX 推理引擎（零 PyTorch / 零 llama.cpp）。

职责：
  - 加载 models/motion/ARDY-mini/ 下的 model.json、tokenizer/tokenizer.json、
    text_encoder.onnx（共享 CPU）与 denoiser.onnx + decoder.onnx（按 lane 独立实例，优先 CUDA）。
  - 支持单窗口（默认 40 帧 = 2.0s @ 20 FPS）与多窗口自回归续写（80 帧 = 4.0s 等）。
  - 输出标准 Core27（cskel27）BVH 文本字节（UTF-8），供 console-garden 重定向到 VRM。
"""

from __future__ import annotations

import glob
import json
import math
import os
import sys
import threading
import time
from typing import Callable

import numpy as np


CORE27_DEFAULT_NAMES = [
    "Hips", "Spine", "Spine1", "Spine2", "Spine3", "Neck", "Head",
    "RightShoulder", "RightArm", "RightForeArm", "RightHand", "RightHandEnd", "RightHandThumb1",
    "LeftShoulder", "LeftArm", "LeftForeArm", "LeftHand", "LeftHandEnd", "LeftHandThumb1",
    "RightUpLeg", "RightLeg", "RightFoot", "RightToeBase",
    "LeftUpLeg", "LeftLeg", "LeftFoot", "LeftToeBase",
]

CORE27_DEFAULT_PARENTS = [
    -1, 0, 1, 2, 3, 4, 5,
    4, 7, 8, 9, 10, 10,
    4, 13, 14, 15, 16, 16,
    0, 19, 20, 21,
    0, 23, 24, 25,
]


class PortableRandom:
    """Mulberry32 + Marsaglia polar 高斯采样器，跨窗口复用以保持确定性。"""

    def __init__(self, seed: int = 42):
        self.state = int(seed) & 0xFFFFFFFF
        self._spare: float | None = None

    def next_u32(self) -> int:
        self.state = (self.state + 0x6D2B79F5) & 0xFFFFFFFF
        t = self.state
        t = ((t ^ (t >> 15)) * (t | 1)) & 0xFFFFFFFF
        t ^= (t + ((t ^ (t >> 7)) * (t | 61))) & 0xFFFFFFFF
        return (t ^ (t >> 14)) & 0xFFFFFFFF

    def rand(self) -> float:
        return self.next_u32() / 4294967296.0

    def randn_scalar(self) -> float:
        if self._spare is not None:
            v = self._spare
            self._spare = None
            return v
        while True:
            u = 2.0 * self.rand() - 1.0
            v = 2.0 * self.rand() - 1.0
            s = u * u + v * v
            if 0.0 < s < 1.0:
                m = math.sqrt(-2.0 * math.log(s) / s)
                self._spare = v * m
                return u * m

    def randn(self, shape: tuple[int, ...]) -> np.ndarray:
        n = 1
        for d in shape:
            n *= int(d)
        arr = np.empty(n, dtype=np.float32)
        for i in range(n):
            arr[i] = self.randn_scalar()
        return arr.reshape(shape)


def preload_cuda_dlls(log: Callable[[str], None]) -> list[str]:
    """Windows 下预注册 nvidia-*-cu12 的 DLL 目录，免系统级 CUDA Toolkit。"""
    added: list[str] = []
    try:
        import onnxruntime as ort

        if hasattr(ort, "preload_dlls"):
            ort.preload_dlls()
    except Exception as e:
        log(f"ort.preload_dlls() skipped: {e}")

    if os.name != "nt" or not hasattr(os, "add_dll_directory"):
        return added

    candidates: list[str] = []
    env_dir = os.environ.get("GARDEN_CUDA_DLL_DIR", "").strip()
    if env_dir:
        candidates.extend(p.strip() for p in env_dir.split(os.pathsep) if p.strip())

    for sp in list(sys.path):
        if not sp or not os.path.isdir(sp):
            continue
        nv_root = os.path.join(sp, "nvidia")
        if os.path.isdir(nv_root):
            candidates.extend(glob.glob(os.path.join(nv_root, "*", "bin")))
            candidates.extend(glob.glob(os.path.join(nv_root, "*", "lib")))

    seen = set()
    for d in candidates:
        ad = os.path.abspath(d)
        if ad in seen or not os.path.isdir(ad):
            continue
        seen.add(ad)
        try:
            os.add_dll_directory(ad)
            added.append(ad)
        except Exception:
            pass
    if added:
        os.environ["PATH"] = os.pathsep.join(added) + os.pathsep + os.environ.get("PATH", "")
    return added


def _rotmat_to_euler_zxy_deg(R: np.ndarray) -> tuple[float, float, float]:
    """3x3 旋转矩阵 → 内旋 ZXY 欧拉角（度），对应 BVH CHANNELS Zrotation Xrotation Yrotation。"""
    # R = Rz(z) @ Rx(x) @ Ry(y):
    # R[2,1] = sin(x)
    # R[0,1] = -sin(z)*cos(x), R[1,1] = cos(z)*cos(x)
    # R[2,0] = -cos(x)*sin(y), R[2,2] = cos(x)*cos(y)
    sx = float(np.clip(R[2, 1], -1.0, 1.0))
    x = math.asin(sx)
    cx = math.cos(x)
    if abs(cx) > 1e-6:
        z = math.atan2(-float(R[0, 1]), float(R[1, 1]))
        y = math.atan2(-float(R[2, 0]), float(R[2, 2]))
    else:
        y = 0.0
        z = math.atan2(float(R[1, 0]), float(R[0, 0]))
    return math.degrees(z), math.degrees(x), math.degrees(y)


def export_core27_bvh(
    joint_names: list[str],
    parents: list[int],
    neutral_joints: np.ndarray,
    root_positions: np.ndarray,
    local_rotations: np.ndarray,
    fps: float = 20.0,
) -> bytes:
    """将 Core27 (T, 3) 根位移与 (T, 27, 3, 3) 局部旋转矩阵导出为标准 BVH UTF-8 字节。"""
    n_joints = len(joint_names)
    children: list[list[int]] = [[] for _ in range(n_joints)]
    root_idx = 0
    for i, p in enumerate(parents):
        if p < 0:
            root_idx = i
        else:
            children[p].append(i)

    offsets = np.zeros((n_joints, 3), dtype=np.float64)
    for i in range(n_joints):
        if parents[i] < 0:
            offsets[i] = neutral_joints[i]
        else:
            offsets[i] = neutral_joints[i] - neutral_joints[parents[i]]

    dfs_order: list[int] = []
    lines: list[str] = ["HIERARCHY"]

    def emit_joint(idx: int, depth: int) -> None:
        dfs_order.append(idx)
        ind = "  " * depth
        kind = "ROOT" if parents[idx] < 0 else "JOINT"
        lines.append(f"{ind}{kind} {joint_names[idx]}")
        lines.append(f"{ind}{{")
        ox, oy, oz = offsets[idx]
        lines.append(f"{ind}  OFFSET {ox:.6f} {oy:.6f} {oz:.6f}")
        if parents[idx] < 0:
            lines.append(f"{ind}  CHANNELS 6 Xposition Yposition Zposition Zrotation Xrotation Yrotation")
        else:
            lines.append(f"{ind}  CHANNELS 3 Zrotation Xrotation Yrotation")
        if children[idx]:
            for ch in children[idx]:
                emit_joint(ch, depth + 1)
        else:
            lines.append(f"{ind}  End Site")
            lines.append(f"{ind}  {{")
            lines.append(f"{ind}    OFFSET 0.000000 0.050000 0.000000")
            lines.append(f"{ind}  }}")
        lines.append(f"{ind}}}")

    emit_joint(root_idx, 0)

    n_frames = int(local_rotations.shape[0])
    frame_time = 1.0 / max(1.0, float(fps))
    lines.append("MOTION")
    lines.append(f"Frames: {n_frames}")
    lines.append(f"Frame Time: {frame_time:.7f}")

    for f in range(n_frames):
        vals: list[str] = []
        for idx in dfs_order:
            if parents[idx] < 0:
                px, py, pz = root_positions[f]
                vals.append(f"{float(px):.6f} {float(py):.6f} {float(pz):.6f}")
            rz, rx, ry = _rotmat_to_euler_zxy_deg(local_rotations[f, idx])
            vals.append(f"{rz:.4f} {rx:.4f} {ry:.4f}")
        lines.append(" ".join(vals))

    return ("\n".join(lines) + "\n").encode("utf-8")


def build_dry_run_core27_bvh(frames: int = 40, fps: float = 20.0) -> bytes:
    """零模型干跑用的合法静止 Core27 BVH（仅验协议与重定向管线）。"""
    n_joints = len(CORE27_DEFAULT_NAMES)
    neutral = np.zeros((n_joints, 3), dtype=np.float32)
    neutral[0] = [0.0, 0.95, 0.0]
    root_pos = np.repeat(neutral[0:1], frames, axis=0)
    eye = np.eye(3, dtype=np.float32)
    local_rot = np.broadcast_to(eye, (frames, n_joints, 3, 3)).copy()
    return export_core27_bvh(
        CORE27_DEFAULT_NAMES,
        CORE27_DEFAULT_PARENTS,
        neutral,
        root_pos,
        local_rot,
        fps=fps,
    )


def _extract_alphas_cumprod(cfg: dict, timesteps: list[int], log: Callable[[str], None]) -> np.ndarray:
    """从 model.json 提取 DDIM alphas_cumprod；若未显式给出则按余弦调度兜底。"""
    for container in (cfg, cfg.get("diffusion", {}), cfg.get("scheduler", {}), cfg.get("noise_schedule", {})):
        if not isinstance(container, dict):
            continue
        if "alphas_cumprod" in container:
            arr = np.asarray(container["alphas_cumprod"], dtype=np.float64)
            log(f"DDIM schedule loaded from alphas_cumprod (len={len(arr)})")
            return arr
        if "alpha_bars" in container:
            arr = np.asarray(container["alpha_bars"], dtype=np.float64)
            log(f"DDIM schedule loaded from alpha_bars (len={len(arr)})")
            return arr
        if "betas" in container:
            betas = np.asarray(container["betas"], dtype=np.float64)
            arr = np.cumprod(1.0 - betas)
            log(f"DDIM schedule derived from betas (len={len(arr)})")
            return arr
        if "sqrt_alphas_cumprod" in container:
            arr = np.square(np.asarray(container["sqrt_alphas_cumprod"], dtype=np.float64))
            log(f"DDIM schedule derived from sqrt_alphas_cumprod (len={len(arr)})")
            return arr

    # 兜底：标准 cosine schedule（长度覆盖 max(timesteps)+1）
    n_steps = max(max(timesteps) + 1 if timesteps else 10, int(cfg.get("denoising_steps", 10)))
    s = 0.008
    steps = np.arange(n_steps + 1, dtype=np.float64)
    f = np.cos(((steps / n_steps) + s) / (1.0 + s) * math.pi * 0.5) ** 2
    alphas_cumprod = np.clip(f[1:] / f[0], 1e-5, 0.9999)
    log(f"DDIM schedule using cosine fallback (len={len(alphas_cumprod)})")
    return alphas_cumprod


class _ArdyLane:
    """单条动作生成车道：独立 denoiser + decoder 会话与互斥锁。"""

    def __init__(self, lane_id: int, denoiser, decoder, provider: str):
        self.lane_id = lane_id
        self.denoiser = denoiser
        self.decoder = decoder
        self.provider = provider
        self.lock = threading.Lock()
        self.decoder_out_names = [o.name for o in decoder.get_outputs()]


class ArdyEngine:
    """ARDY Mini 单进程多车道纯 ONNX 引擎。"""

    def __init__(
        self,
        model_dir: str,
        lanes: int = 1,
        device: str = "auto",
        cpu_threads: int = 4,
        log: Callable[[str], None] | None = None,
    ):
        import onnxruntime as ort
        from tokenizers import Tokenizer

        self.model_dir = os.path.abspath(model_dir)
        self.log = log or (lambda _m: None)
        self.lanes_count = max(1, min(2, int(lanes)))
        self.device_pref = (device or "auto").strip().lower()

        cfg_path = os.path.join(self.model_dir, "model.json")
        tok_path = os.path.join(self.model_dir, "tokenizer", "tokenizer.json")
        te_path = os.path.join(self.model_dir, "text_encoder.onnx")
        den_path = os.path.join(self.model_dir, "denoiser.onnx")
        dec_path = os.path.join(self.model_dir, "decoder.onnx")
        for p in (cfg_path, tok_path, te_path, den_path, dec_path):
            if not os.path.isfile(p):
                raise FileNotFoundError(f"缺少 ARDY Mini 权重文件：{p}")

        with open(cfg_path, "r", encoding="utf-8") as f:
            self.cfg = json.load(f)

        skel = self.cfg.get("skeleton", {})
        self.skeleton_name = str(skel.get("name", "cskel27"))
        self.joint_names = list(skel.get("joint_names", CORE27_DEFAULT_NAMES))
        self.parents = [int(p) for p in skel.get("parents", CORE27_DEFAULT_PARENTS)]
        self.neutral_joints = np.asarray(skel["neutral_joints"], dtype=np.float32)

        self.fps = float(self.cfg.get("fps", 20))
        self.generation_frames = int(self.cfg.get("generation_frames", 40))
        self.generation_tokens = int(self.cfg.get("generation_tokens", 10))
        self.history_frames = int(self.cfg.get("history_frames", 40))
        self.history_tokens = int(self.cfg.get("history_tokens", 10))
        self.max_frames = int(self.cfg.get("max_frames", 80))
        self.max_tokens = int(self.cfg.get("max_tokens", 20))
        self.hybrid_dim = int(self.cfg.get("hybrid_dim", 148))
        self.num_frames_per_token = int(self.cfg.get("num_frames_per_token", 4))
        env_cfg = os.environ.get("GARDEN_MOTION_CFG_WEIGHT", "").strip()
        if env_cfg:
            self.default_cfg_weight = float(env_cfg)
        else:
            self.default_cfg_weight = float(self.cfg.get("default_cfg_weight", 3.5))
        self.timesteps = [int(t) for t in self.cfg.get("timesteps", [9, 8, 7, 6, 5, 4, 3, 2, 1, 0])]
        self.alphas_cumprod = _extract_alphas_cumprod(self.cfg, self.timesteps, self.log)

        rec = self.cfg["recenter"]
        self.root_mean = np.asarray(rec["root_mean"], dtype=np.float64)
        self.root_std = np.asarray(rec["root_std"], dtype=np.float64)
        q = self.cfg["latent_quantization"]
        self.q_mean = np.asarray(q["mean"], dtype=np.float64)
        self.q_std = np.asarray(q["std"], dtype=np.float64)
        self.q_hw = np.asarray(q["levels"], dtype=np.float64) // 2

        if self.device_pref != "cpu":
            added = preload_cuda_dlls(self.log)
            if added:
                self.log(f"CUDA DLL dirs registered: {len(added)}")

        self.tokenizer = Tokenizer.from_file(tok_path)

        # 共享 text_encoder.onnx（CPU，多车道共用一份）
        t0 = time.time()
        te_opts = ort.SessionOptions()
        te_opts.intra_op_num_threads = max(1, min(int(cpu_threads), 4))
        te_opts.inter_op_num_threads = 1
        te_opts.log_severity_level = 3
        self.text_encoder = ort.InferenceSession(te_path, sess_options=te_opts, providers=["CPUExecutionProvider"])
        self.te_input_names = {i.name for i in self.text_encoder.get_inputs()}
        self.te_lock = threading.Lock()
        self.log(f"ARDY text_encoder ready (CPU) in {time.time() - t0:.2f}s")

        # 按车道实例化 denoiser + decoder（优先 CUDA，失败回退 CPU）
        self.lanes: list[_ArdyLane] = []
        self._lane_args = (ort, den_path, dec_path, cpu_threads)
        self.resize_lanes(self.lanes_count)

    def resize_lanes(self, count: int):
        """Called by the reader only after all pending jobs have drained."""
        if count not in (1, 2):
            raise ValueError("expected one or two lanes")
        del self.lanes[count:]
        for idx in range(len(self.lanes), count):
            tl = time.time()
            den, dec, prov = self._create_lane_sessions(*self._lane_args)
            self.lanes.append(_ArdyLane(idx, den, dec, prov))
            self.log(f"ARDY lane={idx} ready ({prov}) in {time.time() - tl:.2f}s")

        self.lanes_count = count

    def _create_lane_sessions(self, ort, den_path: str, dec_path: str, cpu_threads: int):
        opts = ort.SessionOptions()
        opts.intra_op_num_threads = max(1, min(int(cpu_threads), 4))
        opts.inter_op_num_threads = 1
        opts.log_severity_level = 3

        avail = ort.get_available_providers()
        use_cuda = self.device_pref != "cpu" and "CUDAExecutionProvider" in avail
        if use_cuda:
            try:
                providers = ["CUDAExecutionProvider", "CPUExecutionProvider"]
                den = ort.InferenceSession(den_path, sess_options=opts, providers=providers)
                dec = ort.InferenceSession(dec_path, sess_options=opts, providers=providers)
                active = den.get_providers()[0] if den.get_providers() else "CUDAExecutionProvider"
                return den, dec, active
            except Exception as e:
                self.log(f"CUDAExecutionProvider 初始化失败，回退 CPU：{type(e).__name__}: {e}")

        den = ort.InferenceSession(den_path, sess_options=opts, providers=["CPUExecutionProvider"])
        dec = ort.InferenceSession(dec_path, sess_options=opts, providers=["CPUExecutionProvider"])
        return den, dec, "CPUExecutionProvider"

    def encode_text(self, prompt: str) -> np.ndarray:
        enc = self.tokenizer.encode(prompt)
        ids = np.asarray([enc.ids], dtype=np.int64)
        mask = np.asarray([enc.attention_mask], dtype=np.int64)
        feeds = {"input_ids": ids, "attention_mask": mask}
        if "token_type_ids" in self.te_input_names:
            type_ids = getattr(enc, "type_ids", None)
            if type_ids is None or len(type_ids) != len(enc.ids):
                type_ids = [0] * len(enc.ids)
            feeds["token_type_ids"] = np.asarray([type_ids], dtype=np.int64)
        with self.te_lock:
            out = self.text_encoder.run(None, feeds)[0]
        return np.asarray(out, dtype=np.float32)

    def _denoise_window(
        self,
        lane: _ArdyLane,
        text_cond: np.ndarray,
        hist: np.ndarray | None,
        n_gen_tokens: int,
        first_heading_angle: float,
        cfg_weight: float,
        rng: PortableRandom,
    ) -> np.ndarray:
        m = int(hist.shape[1]) if hist is not None else 0
        n = int(n_gen_tokens)
        total_tok = m + n

        x = np.zeros((1, self.max_tokens, self.hybrid_dim), dtype=np.float32)
        if hist is not None and m > 0:
            x[:, :m, :] = hist
        x[:, m:total_tok, :] = rng.randn((1, n, self.hybrid_dim))

        history_mask = np.zeros((1, self.max_frames), dtype=np.float32)
        generation_mask = np.zeros((1, self.max_frames), dtype=np.float32)
        history_token_mask = np.zeros((1, self.max_tokens), dtype=np.float32)
        generation_token_mask = np.zeros((1, self.max_tokens), dtype=np.float32)
        if m > 0:
            history_mask[:, : m * self.num_frames_per_token] = 1.0
            history_token_mask[:, :m] = 1.0
        generation_mask[:, m * self.num_frames_per_token : total_tok * self.num_frames_per_token] = 1.0
        generation_token_mask[:, m:total_tok] = 1.0

        cfg_arr = np.asarray([cfg_weight], dtype=np.float32)
        h_len = np.asarray([m], dtype=np.int64)
        g_len = np.asarray([n], dtype=np.int64)
        ang_arr = np.asarray([first_heading_angle], dtype=np.float32)

        steps = self.timesteps
        for step_idx, t in enumerate(steps):
            feeds = {
                "cfg_weight": cfg_arr,
                "x": x,
                "history_len": h_len,
                "generation_len": g_len,
                "history_mask": history_mask,
                "generation_mask": generation_mask,
                "history_token_mask": history_token_mask,
                "generation_token_mask": generation_token_mask,
                "text_conditions": text_cond,
                "timestep": np.asarray([t], dtype=np.int64),
                "first_heading_angle": ang_arr,
            }
            pred_x0 = np.asarray(lane.denoiser.run(None, feeds)[0], dtype=np.float32)

            if step_idx + 1 < len(steps):
                t_prev = steps[step_idx + 1]
                a_t = float(self.alphas_cumprod[min(t, len(self.alphas_cumprod) - 1)])
                a_prev = float(self.alphas_cumprod[min(t_prev, len(self.alphas_cumprod) - 1)])
                sqrt_a_t = math.sqrt(max(a_t, 1e-8))
                sqrt_1m_a_t = math.sqrt(max(1.0 - a_t, 1e-8))
                sqrt_a_prev = math.sqrt(max(a_prev, 1e-8))
                sqrt_1m_a_prev = math.sqrt(max(1.0 - a_prev, 0.0))

                cur_gen = x[:, m:total_tok, :]
                x0_gen = pred_x0[:, m:total_tok, :]
                eps = (cur_gen - sqrt_a_t * x0_gen) / sqrt_1m_a_t
                x[:, m:total_tok, :] = (sqrt_a_prev * x0_gen + sqrt_1m_a_prev * eps).astype(np.float32)
            else:
                x[:, m:total_tok, :] = pred_x0[:, m:total_tok, :]

            if hist is not None and m > 0:
                x[:, :m, :] = hist

        return x[0, :total_tok, :].copy()

    def _decode(self, lane: _ArdyLane, h: np.ndarray, total_tokens: int, pos: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
        tokens_pad = np.zeros((1, self.max_tokens, self.hybrid_dim), dtype=np.float32)
        tokens_pad[0, :total_tokens, :] = h[:total_tokens]
        pad_mask = np.zeros((1, self.max_frames), dtype=np.float32)
        pad_mask[0, : total_tokens * self.num_frames_per_token] = 1.0
        g_trans = np.asarray(pos, dtype=np.float32).reshape(1, 3)

        outputs = lane.decoder.run(
            None,
            {
                "hybrid_tokens": tokens_pad,
                "motion_pad_mask": pad_mask,
                "global_translation": g_trans,
            },
        )
        out_map = dict(zip(lane.decoder_out_names, outputs))
        local_rot = np.asarray(out_map["local_rotations"][0], dtype=np.float32)
        root_pos = np.asarray(out_map["root_positions"][0], dtype=np.float32)
        return root_pos, local_rot

    def generate(
        self,
        prompt: str,
        posture: str = "standing",
        lane_id: int = 0,
        target_frames: int | None = None,
        seed: int | None = None,
        cfg_weight: float | None = None,
    ) -> tuple[bytes, dict]:
        """生成 Core27 BVH 字节与耗时摘要。"""
        t0 = time.time()
        clean_prompt = prompt.strip()
        if not clean_prompt:
            raise ValueError("动作提示词为空")

        frames_wanted = int(target_frames) if target_frames and target_frames > 0 else 80  # 4 s at 20 fps, independent of the model window
        frames_wanted = max(self.num_frames_per_token, min(frames_wanted, 400))
        cfg_w = float(cfg_weight) if cfg_weight is not None else self.default_cfg_weight
        rng_seed = int(seed) if seed is not None else (int(time.time() * 1000) & 0x7FFFFFFF)
        rng = PortableRandom(rng_seed)

        t_enc = time.time()
        text_cond = self.encode_text(clean_prompt)
        encode_ms = int(round((time.time() - t_enc) * 1000))

        lane = self.lanes[int(lane_id) % len(self.lanes)]
        all_root: list[np.ndarray] = []
        all_rot: list[np.ndarray] = []

        hist: np.ndarray | None = None
        pos = np.zeros(3, dtype=np.float32)
        ang = 0.0
        collected = 0
        windows = 0

        t_diff = time.time()
        with lane.lock:
            while collected < frames_wanted:
                m = int(hist.shape[1]) if hist is not None else 0
                n = self.generation_tokens
                h = self._denoise_window(lane, text_cond, hist, n, ang, cfg_w, rng)

                # 与 ARDY Mini 官方多窗口续写口径对齐：recenter + latent quantization
                raw = h[:, :20].reshape(-1, 5).astype(np.float64) * self.root_std + self.root_mean
                shift = raw[-1, :3].astype(np.float32)
                shift[1] = 0.0
                raw[:, :3] -= shift
                h[:, :20] = ((raw - self.root_mean) / self.root_std).reshape(len(h), 20).astype(np.float32)
                h[:, 20:] = (
                    np.rint(np.clip(h[:, 20:] * self.q_std + self.q_mean, -1.0, 1.0) * self.q_hw) / self.q_hw
                    - self.q_mean
                ) / self.q_std
                pos = pos + shift
                ang = float(np.arctan2(raw[-self.history_frames, 4], raw[-self.history_frames, 3]))

                root_pos, local_rot = self._decode(lane, h, m + n, pos)
                start_f = m * self.num_frames_per_token
                end_f = (m + n) * self.num_frames_per_token
                all_root.append(root_pos[start_f:end_f])
                all_rot.append(local_rot[start_f:end_f])

                collected += end_f - start_f
                windows += 1
                hist = h[None, -self.history_tokens :].copy()
        infer_ms = int(round((time.time() - t_diff) * 1000))

        t_bvh = time.time()
        cat_root = np.concatenate(all_root, axis=0)[:frames_wanted]
        cat_rot = np.concatenate(all_rot, axis=0)[:frames_wanted]
        bvh_bytes = export_core27_bvh(
            self.joint_names,
            self.parents,
            self.neutral_joints,
            cat_root,
            cat_rot,
            fps=self.fps,
        )
        bvh_ms = int(round((time.time() - t_bvh) * 1000))

        timings = {
            "encodeMs": encode_ms,
            "inferMs": infer_ms,
            "bvhMs": bvh_ms,
            "totalMs": int(round((time.time() - t0) * 1000)),
            "frames": int(cat_rot.shape[0]),
            "fps": self.fps,
            "windows": windows,
            "lane": lane.lane_id,
            "provider": lane.provider,
            "posture": posture,
        }
        return bvh_bytes, timings

    def summary(self) -> dict:
        return {
            "engine": "ardy-mini-onnx",
            "skeleton": self.skeleton_name,
            "fps": self.fps,
            "lanes": len(self.lanes),
            "providers": [l.provider for l in self.lanes],
            "modelDir": self.model_dir,
        }
