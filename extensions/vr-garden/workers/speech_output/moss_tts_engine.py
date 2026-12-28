"""MOSS-TTS-Nano-100M-ONNX + MOSS-Audio-Tokenizer-Nano-ONNX 纯 CPU 推理引擎。

改编自 OpenMOSS/MOSS-TTS-Nano（Apache-2.0）的 ort_cpu_runtime.py / onnx_tts_runtime.py：
  https://github.com/OpenMOSS/MOSS-TTS-Nano
只保留「参考音色克隆 + fixed 采样帧」这一条推理路径：
  1. 参考音色 WAV → audio_tokenizer_encode → 参考音频 codes（约 12.5 帧/秒）
  2. 文本 → SentencePiece(tokenizer.model) → 与参考 codes 拼成 17 宽的行序列 → prefill
  3. 每帧：local_fixed_sampled_frame 采样 16 个 codebook token → decode_step 推进 KV cache
  4. 全部帧 → audio_tokenizer_decode_full → 48 kHz 双声道波形
  5. 语速(speed) 用 WSOLA 时间伸缩；音量(volume) 线性增益；输出 PCM16 WAV

不依赖 torch / torchaudio / WeTextProcessing：只用 numpy、onnxruntime、sentencepiece、soundfile。
重采样用线性插值（参考音色 24kHz→48kHz），对音色编码足够。
拼法完全沿用上游实现（build_voice_clone_request_rows / generate_audio_frames / 等）。
"""

from __future__ import annotations

import json
import math
import os
import time
import wave

import numpy as np
import onnxruntime as ort

try:
    import sentencepiece as spm
except Exception:  # pragma: no cover
    spm = None

try:
    import soundfile as sf
except Exception:  # pragma: no cover
    sf = None

# ── 与上游一致的常量 ──────────────────────────────────────────────────────
SAMPLE_RATE = 48000
CHANNELS = 2
RAISE_ON_BAD_EOS = False


def _proc_mem_mb():
    """当前进程工作集（MB），仅诊断用；Windows 用 psapi GetProcessMemoryInfo，失败返回 None。

    2026-12-23（fish）：低开销（一次系统调用），不引入 psutil 依赖，不抛异常。
    """
    try:
        if os.name == "nt":
            import ctypes
            from ctypes import wintypes

            class _PMC(ctypes.Structure):
                _fields_ = [
                    ("cb", wintypes.DWORD),
                    ("PageFaultCount", wintypes.DWORD),
                    ("PeakWorkingSetSize", ctypes.c_size_t),
                    ("WorkingSetSize", ctypes.c_size_t),
                    ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                    ("PagefileUsage", ctypes.c_size_t),
                    ("PeakPagefileUsage", ctypes.c_size_t),
                ]

            pmc = _PMC()
            pmc.cb = ctypes.sizeof(_PMC)
            kern = ctypes.windll.kernel32
            psapi = ctypes.windll.psapi
            # 2026-12-23 审查 L1：显式声明 restype/argtypes。不设 restype 时 ctypes 默认按 c_int
            # 取返回值，64 位下句柄会被截断。
            kern.GetCurrentProcess.restype = wintypes.HANDLE
            psapi.GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD]
            psapi.GetProcessMemoryInfo.restype = wintypes.BOOL
            handle = kern.GetCurrentProcess()
            if not psapi.GetProcessMemoryInfo(handle, ctypes.byref(pmc), pmc.cb):
                return None
            return round(pmc.WorkingSetSize / 1048576.0, 1)
        try:
            with open("/proc/self/statm", "r", encoding="ascii") as f:
                pages = int(f.read().split()[1])
            return round(pages * (os.sysconf("SC_PAGE_SIZE") / 1048576.0), 1)
        except Exception:
            return None
    except Exception:
        return None


def _linear_resample(x: np.ndarray, src_sr: int, dst_sr: int) -> np.ndarray:
    if src_sr == dst_sr or x.size == 0:
        return x.astype(np.float32, copy=False)
    n_dst = int(round(x.shape[0] * dst_sr / float(src_sr)))
    if n_dst <= 0:
        return np.zeros((0,), dtype=np.float32)
    # 以源采样点为锚做线性插值；整数倍（24k→48k）时天然退化为复制插值
    src_idx = np.linspace(0.0, x.shape[0] - 1, num=n_dst, dtype=np.float64)
    return np.interp(src_idx, np.arange(x.shape[0], dtype=np.float64), x.astype(np.float64)).astype(np.float32)


def load_wav_for_codec(path: str, target_sr: int = SAMPLE_RATE, target_channels: int = CHANNELS):
    """读参考音色 WAV → (2, N) float32 立体声、48kHz。支持 8/16/24/32-bit PCM 与 float。"""
    if sf is not None:
        data, sr = sf.read(path, dtype="float32", always_2d=True)
    else:
        with wave.open(path, "rb") as w:
            ch = w.getnchannels(); sw = w.getsampwidth(); sr = w.getframerate(); raw = w.readframes(w.getnframes())
        if sw != 2:
            raise ValueError(f"soundfile 不可用且 WAV 不是 16-bit PCM：{path}")
        data = np.frombuffer(raw, dtype="<i2").astype(np.float32).reshape(-1, ch) / 32768.0
    # data: (frames, ch)
    if data.shape[1] != target_channels:
        if data.shape[1] == 1 and target_channels > 1:
            data = np.repeat(data, target_channels, axis=1)
        elif data.shape[1] > 1 and target_channels == 1:
            data = data.mean(axis=1, keepdims=True)
        else:
            raise ValueError(f"不支持的声道数转换：{data.shape[1]} -> {target_channels}")
    if sr != target_sr:
        chans = [_linear_resample(data[:, c], sr, target_sr) for c in range(data.shape[1])]
        data = np.stack(chans, axis=1)
    return np.ascontiguousarray(data.T.astype(np.float32))  # (ch, N)


def _wsola_time_stretch(x: np.ndarray, speed: float, sr: int) -> np.ndarray:
    """WSOLA 时间伸缩（变速不变调）。

    speed > 1 语速变快（时长变短）；speed < 1 变慢（时长变长）。
    x: (N, C) float32；返回 (N', C) float32。
    """
    if abs(speed - 1.0) < 1e-4 or x.size == 0:
        return x
    speed = float(np.clip(speed, 0.5, 2.0))
    n_in = x.shape[0]
    win_len = int(sr * 0.040)
    hop = int(sr * 0.020)
    if win_len < 8 or n_in < win_len * 2:
        n_out = max(1, int(round(n_in / speed)))
        idx = np.linspace(0, n_in - 1, num=n_out, dtype=np.float64)
        out = np.empty((n_out, x.shape[1]), dtype=np.float32)
        for c in range(x.shape[1]):
            out[:, c] = np.interp(idx, np.arange(n_in, dtype=np.float64), x[:, c]).astype(np.float32)
        return out
    win = np.hanning(win_len).astype(np.float32)[:, None]
    out_len = int(math.ceil(n_in / speed)) + win_len * 2
    out = np.zeros((out_len, x.shape[1]), dtype=np.float32)
    cov = np.zeros(out_len, dtype=np.float32)
    in_positions = [0.0]
    while in_positions[-1] + win_len < n_in:
        in_positions.append(in_positions[-1] + hop * speed)
    prev_tail = None
    out_pos = 0
    search = hop // 2
    for pos in in_positions:
        base = int(round(pos))
        if base + win_len > n_in:
            base = n_in - win_len
        if prev_tail is not None and base - search >= 0 and base + win_len + search <= n_in:
            ref = prev_tail[:, 0]
            best, best_d = base, None
            for off in range(-search, search + 1, 8):
                seg = x[base + off: base + off + hop, 0]
                d = float(np.dot(seg, ref))
                if best_d is None or d > best_d:
                    best_d, best = d, base + off
            base = best
        seg = x[base: base + win_len]
        if out_pos + win_len > out.shape[0]:
            na = out_pos + win_len - out.shape[0]
            out = np.concatenate([out, np.zeros((na, x.shape[1]), dtype=np.float32)])
            cov = np.concatenate([cov, np.zeros(na, dtype=np.float32)])
        out[out_pos: out_pos + win_len] += seg * win
        cov[out_pos: out_pos + win_len] += win[:, 0] ** 2
        prev_tail = x[base: base + hop]
        out_pos += hop
    cov = np.maximum(cov[: out_pos + win_len], 1e-4)[:, None]
    out = out[: out_pos + win_len] / cov
    target_len = max(1, int(round(n_in / speed)))
    return out[:target_len].astype(np.float32)


class MossCodec:
    """共享的 Audio-Tokenizer 编解码器（encode + decode_full）。

    2026-12-17 并发模式：多套生成核（每 lane 一份）共用这一份编解码器，
    不再每套各加载一遍。只读会话、无状态，可被多线程同时调用。
    """

    def __init__(self, codec_dir: str, threads: int = 4, log=None):
        self.codec_dir = os.path.abspath(codec_dir)
        self.threads = max(1, int(threads))
        self.log = log or (lambda *_a, **_k: None)
        with open(os.path.join(self.codec_dir, "codec_browser_onnx_meta.json"), "r", encoding="utf-8") as f:
            self.meta = json.load(f)
        c = self.meta["files"]
        cc = lambda name: os.path.join(self.codec_dir, c[name])
        t0 = time.time()
        self.encode = self._session(cc("encode"))
        self.decode = self._session(cc("decode_full"))
        self.log(f"MOSS codec sessions loaded in {time.time() - t0:.2f}s (threads={self.threads})")

    def _session(self, path: str):
        so = ort.SessionOptions()
        so.intra_op_num_threads = self.threads
        so.inter_op_num_threads = 1
        so.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
        so.log_severity_level = 3
        return ort.InferenceSession(path, sess_options=so, providers=["CPUExecutionProvider"])


class MossTtsEngine:
    """一台常驻的 MOSS-TTS ONNX 推理引擎（CPU）。线程数固定，无 GPU 依赖。

    2026-12-17：可选 `shared_codec`（[`MossCodec`]）。传入时本实例只加载
    「生成核」（prefill / decode_step / local_fixed_sampled_frame），编解码
    （encode / decode_full）复用共享那一份 —— 并发模式下两套生成核共用一套编解码器。
    """

    def __init__(self, tts_dir: str, codec_dir: str, threads: int = 4, log=None, shared_codec: MossCodec | None = None):
        self.tts_dir = os.path.abspath(tts_dir)
        self.codec_dir = os.path.abspath(codec_dir)
        self.threads = max(1, int(threads))
        self.log = log or (lambda *_a, **_k: None)
        with open(os.path.join(self.tts_dir, "browser_poc_manifest.json"), "r", encoding="utf-8") as f:
            self.manifest = json.load(f)
        with open(os.path.join(self.tts_dir, "tts_browser_onnx_meta.json"), "r", encoding="utf-8") as f:
            self.tts_meta = json.load(f)
        if shared_codec is not None:
            self.codec_meta = shared_codec.meta
            self._codec = shared_codec
        else:
            with open(os.path.join(self.codec_dir, "codec_browser_onnx_meta.json"), "r", encoding="utf-8") as f:
                self.codec_meta = json.load(f)
            self._codec = None
        self.cfg = self.manifest["tts_config"]
        self.defaults = dict(self.manifest["generation_defaults"])
        self.rng = np.random.default_rng(1234)
        self._sessions = {}
        self._ref_cache = {}
        # 2026-12-23 审查 L2：实例级可变诊断字段——并发/串行调用时每次覆盖；
        # 只作为「最近一次 generate_frames」的便捷回显，仅供串行调用使用（见 docstring）。
        self.last_gen_diag = None
        self._load_sessions()
        self._tokenizer = None
        if spm is not None:
            tok_path = os.path.join(self.tts_dir, self.manifest["model_files"].get("tokenizer_model", "tokenizer.model"))
            if os.path.isfile(tok_path):
                self._tokenizer = spm.SentencePieceProcessor(model_file=tok_path)

    # ── 加载 ────────────────────────────────────────────────────────────
    def _session(self, path: str):
        so = ort.SessionOptions()
        so.intra_op_num_threads = self.threads
        so.inter_op_num_threads = 1
        so.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
        so.log_severity_level = 3
        return ort.InferenceSession(path, sess_options=so, providers=["CPUExecutionProvider"])

    def _load_sessions(self):
        files = self.tts_meta["files"]
        t = lambda name: os.path.join(self.tts_dir, files[name])
        c = self.codec_meta["files"]
        cc = lambda name: os.path.join(self.codec_dir, c[name])
        t0 = time.time()
        # 生成核（每套各自加载一份）
        self._sessions["prefill"] = self._session(t("prefill"))
        self._sessions["decode"] = self._session(t("decode_step"))
        self._sessions["local_fixed_sampled_frame"] = self._session(t("local_fixed_sampled_frame"))
        if self._codec is not None:
            # 并发模式：编解码器共用一份（不在这里加载第二次）
            self._sessions["codec_encode"] = self._codec.encode
            self._sessions["codec_decode"] = self._codec.decode
            self.log(f"MOSS gen-core sessions loaded in {time.time() - t0:.2f}s (threads={self.threads}, codec=shared)")
        else:
            self._sessions["codec_encode"] = self._session(cc("encode"))
            self._sessions["codec_decode"] = self._session(cc("decode_full"))
            self.log(f"MOSS ONNX sessions loaded in {time.time() - t0:.2f}s (threads={self.threads})")

    # ── 文本 ────────────────────────────────────────────────────────────
    def encode_text(self, text: str):
        if self._tokenizer is None:
            raise RuntimeError("sentencepiece 不可用或 tokenizer.model 缺失，无法编码文本")
        return [int(t) for t in self._tokenizer.encode(str(text or ""), out_type=int)]

    def count_text_tokens(self, text: str) -> int:
        try:
            return len(self.encode_text(text))
        except Exception:
            return len(text)

    @staticmethod
    def _contains_cjk(s: str) -> bool:
        return any(("\u4e00" <= ch <= "\u9fff") or ("\u3040" <= ch <= "\u30ff") or ("\uac00" <= ch <= "\ud7af") for ch in s)

    def _prepare_text(self, text: str) -> str:
        t = " ".join(str(text or "").split()).strip()
        if not t:
            raise ValueError("text 为空")
        if self._contains_cjk(t):
            if t[-1] not in ".!?。！？；;":
                t += "。"
            return t
        if t[:1].islower():
            t = t[:1].upper() + t[1:]
        if t[-1].isalnum():
            t += "."
        return t

    def split_text(self, text: str, max_tokens: int = 75):
        """按 token 预算切句；优先在句末/逗号/空格处断开。"""
        t = str(text or "").strip()
        if not t:
            return []
        if self.count_text_tokens(t) <= max_tokens:
            return [t]
        pref = set("，,、；;：:。！？!?；; ") | set(".!?")
        out, rest = [], t
        while rest:
            if self.count_text_tokens(rest) <= max_tokens:
                out.append(rest)
                break
            lo, hi, best = 1, len(rest), 1
            while lo <= hi:
                mid = (lo + hi) // 2
                if self.count_text_tokens(rest[:mid].strip()) <= max_tokens:
                    best = mid; lo = mid + 1
                else:
                    hi = mid - 1
            cut = best
            scan_min = max(-1, best - 25)
            for si in range(best - 1, scan_min, -1):
                if rest[si] in pref:
                    cut = si + 1
                    break
            piece = rest[:cut].strip() or rest[:best].strip()
            cut = max(1, cut if rest[:cut].strip() else best)
            out.append(piece)
            rest = rest[cut:].strip()
        return out

    # ── 参考音色编码 ─────────────────────────────────────────────────────
    def encode_reference(self, wav_path: str):
        """参考音色 WAV → [[16 codes], ...]（48kHz 2ch → encode.onnx）。

        2026-12-17 联调优化：按「路径 + mtime + 大小」缓存已校验的参考音色编码，
        同一份音色不再每次请求都重跑 encode.onnx（多人同时说话时省去冷/热重复开销）。
        """
        try:
            st = os.stat(wav_path)
            key = (os.path.abspath(wav_path), int(st.st_mtime_ns), int(st.st_size))
            cached = self._ref_cache.get(key)
            if cached is not None:
                return cached
        except Exception:
            key = None
        waveform = load_wav_for_codec(wav_path)  # (2, N)
        n = int(waveform.shape[1])
        feeds = {"waveform": waveform[None, :, :], "input_lengths": np.asarray([n], dtype=np.int32)}
        outs = self._sessions["codec_encode"].run(None, feeds)
        names = [o.name for o in self._sessions["codec_encode"].get_outputs()]
        named = dict(zip(names, outs))
        codes = np.asarray(named["audio_codes"], dtype=np.int32)
        clen = int(np.asarray(named["audio_code_lengths"]).reshape(-1)[0])
        nq = int(self.codec_meta["codec_config"]["num_quantizers"])
        rows = [[int(codes[0, f, q]) for q in range(nq)] for f in range(clen)]
        if rows and key is not None:
            # 缓存上限 8 条（音色目录通常 3~6 份）
            if len(self._ref_cache) >= 8:
                self._ref_cache.pop(next(iter(self._ref_cache)))
            self._ref_cache[key] = rows
        return rows

    def builtin_voice_codes(self, index: int = 0):
        voices = self.manifest.get("builtin_voices") or []
        if not voices:
            return None, ""
        v = voices[index % len(voices)]
        return [list(r) for r in v["prompt_audio_codes"]], str(v.get("voice", ""))

    # ── 行构造（与上游 build_voice_clone_request_rows 一致）──────────────
    def _text_rows(self, ids):
        w = int(self.cfg["n_vq"]) + 1
        pad = int(self.cfg["audio_pad_token_id"])
        rows = []
        for tid in ids:
            r = [pad] * w
            r[0] = int(tid)
            rows.append(r)
        return rows

    def _audio_prefix_rows(self, codes, slot=None):
        w = int(self.cfg["n_vq"]) + 1
        pad = int(self.cfg["audio_pad_token_id"])
        slot = int(self.cfg["audio_user_slot_token_id"] if slot is None else slot)
        rows = []
        for cr in codes:
            r = [pad] * w
            r[0] = slot
            for i in range(min(len(cr), int(self.cfg["n_vq"]))):
                r[i + 1] = int(cr[i])
            rows.append(r)
        return rows

    def _build_rows(self, prompt_codes, text_ids):
        pt = self.manifest["prompt_templates"]
        prefix = [*pt["user_prompt_prefix_token_ids"], int(self.cfg["audio_start_token_id"])]
        suffix = [
            int(self.cfg["audio_end_token_id"]),
            *pt["user_prompt_after_reference_token_ids"],
            *text_ids,
            *pt["assistant_prompt_prefix_token_ids"],
            int(self.cfg["audio_start_token_id"]),
        ]
        rows = [*self._text_rows(prefix), *self._audio_prefix_rows(prompt_codes), *self._text_rows(suffix)]
        ids = np.asarray([rows], dtype=np.int32)
        mask = np.ones((1, len(rows)), dtype=np.int32)
        return ids, mask

    # ── 帧生成 ───────────────────────────────────────────────────────────
    def _sampled_frame(self, global_hidden, prev_sets):
        size = int(self.tts_meta["model_config"]["audio_codebook_sizes"][0])
        n_vq = int(self.cfg["n_vq"])
        seen = np.zeros((1, n_vq, size), dtype=np.int32)
        for ch, toks in enumerate(prev_sets):
            for tid in toks:
                if 0 <= tid < size:
                    seen[0, ch, tid] = 1
        au = np.asarray([[min(0.99999994, max(0.0, float(self.rng.random()))) for _ in range(n_vq)]], dtype=np.float32)
        ar = np.asarray([min(0.99999994, max(0.0, float(self.rng.random())))], dtype=np.float32)
        outs = self._sessions["local_fixed_sampled_frame"].run(
            None,
            {"global_hidden": global_hidden.astype(np.float32, copy=False), "repetition_seen_mask": seen,
             "assistant_random_u": ar, "audio_random_u": au},
        )
        names = [o.name for o in self._sessions["local_fixed_sampled_frame"].get_outputs()]
        named = dict(zip(names, outs))
        frame = np.asarray(named["frame_token_ids"]).reshape(-1).astype(np.int32).tolist()
        cont = bool(int(np.asarray(named["should_continue"]).reshape(-1)[0]))
        return cont, [int(x) for x in frame]

    def generate_frames(self, prompt_codes, text_ids, max_new_frames=None, seed=None, on_progress=None, diag_out=None):
        """prefill + 逐帧 fixed 采样 + decode_step 推进 KV cache。

        2026-12-23（fish）：返回值改为 (frames, diag) 不了——保持旧签名 `frames` 不破坏调用方，
        诊断信息写进 self.last_gen_diag（每次调用覆盖，供上层日志/回包读取）：
        - stop_reason: 'eos' | 'max_frames' | 'empty'
        - frames, max_frames, elapsed_ms, first_frame_ms, avg_frame_ms
        只做计数/计时，不做任何音频裁剪，也不改变既有生成/采样逻辑。
        2026-12-23 审查 L2：新增可选输出参数 `diag_out`（dict，提供后把本次诊断写入其中，
        不依赖实例级字段 → 并发/串行调用都安全）。不传 `diag_out` 时仍写 `self.last_gen_diag`
        以便既有的串行调用方继续工作（⚠️ self.last_gen_diag 仅限串行调用，并发会被后一次覆盖）。
        """
        t_start = time.time()
        if seed is not None:
            self.rng = np.random.default_rng(int(seed))
        d = self.defaults
        max_frames = int(max_new_frames or d.get("max_new_frames") or 375)
        ids, mask = self._build_rows(prompt_codes, text_ids)
        prefill_out = self._sessions["prefill"].run(None, {"input_ids": ids, "attention_mask": mask})
        pnames = [o.name for o in self._sessions["prefill"].get_outputs()]
        pre = dict(zip(pnames, prefill_out))
        global_hidden = pre["global_hidden"][:, -1, :].astype(np.float32, copy=False)
        past_len = int(mask.sum())
        past = {n.replace("present_", "past_"): pre[n] for n in self.tts_meta["onnx"]["prefill_output_names"][1:]}
        frames = []
        prev_sets = [set() for _ in range(int(self.cfg["n_vq"]))]
        next_row = np.full((1, 1, int(self.cfg["n_vq"]) + 1), int(self.cfg["audio_pad_token_id"]), dtype=np.int32)
        next_row[0, 0, 0] = int(self.cfg["audio_assistant_slot_token_id"])
        decode_input_names = list(self.tts_meta["onnx"]["decode_input_names"][2:])
        decode_out_names = list(self.tts_meta["onnx"]["decode_output_names"][1:])
        first_frame_ms = None
        stop_reason = "max_frames"
        for step in range(max_frames):
            cont, frame = self._sampled_frame(global_hidden, prev_sets)
            if not cont:
                stop_reason = "eos"
                break
            if first_frame_ms is None:
                first_frame_ms = int(round((time.time() - t_start) * 1000))
            for ch, tok in enumerate(frame):
                prev_sets[ch].add(tok)
            frames.append(frame)
            for i, tok in enumerate(frame):
                next_row[0, 0, i + 1] = int(tok)
            feeds = {"input_ids": next_row, "past_valid_lengths": np.asarray([past_len], dtype=np.int32)}
            for n in decode_input_names:
                feeds[n] = past[n]
            dout = self._sessions["decode"].run(None, feeds)
            dnames = [o.name for o in self._sessions["decode"].get_outputs()]
            dn = dict(zip(dnames, dout))
            global_hidden = dn["global_hidden"][:, -1, :].astype(np.float32, copy=False)
            past_len += 1
            past = {n.replace("present_", "past_"): dn[n] for n in decode_out_names}
            if on_progress is not None and (step + 1) % 25 == 0:
                on_progress(step + 1, max_frames)
        if not frames:
            stop_reason = "empty"
        elapsed_ms = int(round((time.time() - t_start) * 1000))
        diag = {
            "stopReason": stop_reason,
            "frames": len(frames),
            "maxFrames": max_frames,
            "elapsedMs": elapsed_ms,
            "firstFrameMs": first_frame_ms,
            "avgFrameMs": round(elapsed_ms / len(frames), 1) if frames else None,
        }
        if isinstance(diag_out, dict):
            diag_out.update(diag)
        self.last_gen_diag = diag
        return frames

    # ── 解码 ─────────────────────────────────────────────────────────────
    def decode_frames(self, frames):
        """[[16 codes], ...] → (samples, 2) float32 波形（48k）。"""
        if not frames:
            return np.zeros((0, CHANNELS), dtype=np.float32)
        arr = np.asarray([frames], dtype=np.int32)
        n = len(frames)
        outs = self._sessions["codec_decode"].run(None, {"audio_codes": arr, "audio_code_lengths": np.asarray([n], dtype=np.int32)})
        names = [o.name for o in self._sessions["codec_decode"].get_outputs()]
        named = dict(zip(names, outs))
        alen = int(np.asarray(named["audio_lengths"]).reshape(-1)[0])
        audio = np.asarray(named["audio"], dtype=np.float32)
        # audio: (1, ch, len)
        audio = audio[0, :, :alen]
        return np.ascontiguousarray(audio.T)  # (alen, ch)

    # ── 高层合成 ─────────────────────────────────────────────────────────
    def synthesize(self, text: str, voice_path: str | None = None, speed: float = 1.0, volume: float = 1.0,
                   max_new_frames: int | None = None, seed: int | None = None):
        """返回 dict: wav_bytes, duration_ms, sample_rate, channels, voice(信息), frames, elapsedMs。

        2026-12-23（fish）：附加低开销诊断（genDiag / memMb），不改音频行为。
        """
        t0 = time.time()
        mem_start = _proc_mem_mb()
        voice, prompt_codes = self._resolve_voice(voice_path)
        prepared = self._prepare_text(text)
        chunks = self.split_text(prepared, max_tokens=75)
        all_wav = []
        total_frames = 0
        gen_diags = []
        default_max_frames = int(max_new_frames or self.defaults.get("max_new_frames") or 375)
        for ci, chunk in enumerate(chunks):
            ids = self.encode_text(chunk)
            # 用 diag_out 拿到本次诊断（不依赖实例级 last_gen_diag 的并发覆盖问题）
            diag = {}
            visible_chars = sum(1 for ch in chunk if not ch.isspace())
            est_units = max(len(ids), visible_chars)
            cap_frames = min(default_max_frames, max(45, int(round(est_units * 8 + 30))))
            first_seed = seed if ci == 0 else None
            frames = self.generate_frames(prompt_codes, ids, max_new_frames=cap_frames, seed=first_seed, diag_out=diag)
            if diag.get("stopReason") == "max_frames":
                retry_seed = (int(first_seed) + 1) if first_seed is not None else None
                retry_diag = {}
                try:
                    retry_frames = self.generate_frames(prompt_codes, ids, max_new_frames=cap_frames, seed=retry_seed, diag_out=retry_diag)
                except Exception as e:
                    raise RuntimeError(
                        f"语音合成未正常结束（首轮触发 max_frames={cap_frames}，重试异常：{type(e).__name__}: {e}）"
                    ) from e
                if retry_frames and retry_diag.get("stopReason") == "eos":
                    frames = retry_frames
                    diag = retry_diag
                    diag["retried"] = True
                else:
                    retry_stop = retry_diag.get("stopReason") or ("empty" if not retry_frames else "unknown")
                    raise RuntimeError(
                        f"语音合成未正常结束（首轮 max_frames={cap_frames}，重试 stopReason={retry_stop}，frames={len(retry_frames) if retry_frames else 0}）"
                    )
            total_frames += len(frames)
            if diag:
                gen_diags.append(dict(diag))
            audio = self.decode_frames(frames)
            if audio.shape[0] == 0:
                continue
            # 截掉明显的开头静音（能量非常低的帧）
            audio = self._trim_head_silence(audio)
            all_wav.append(audio)
            if ci < len(chunks) - 1:
                gap = int(SAMPLE_RATE * 0.12)
                all_wav.append(np.zeros((gap, CHANNELS), dtype=np.float32))
        if not all_wav:
            raise RuntimeError("模型没有生成任何音频帧（可能是文本无法合成）")
        wavef = np.concatenate(all_wav, axis=0).astype(np.float32)
        wavef = self._postprocess(wavef, speed, volume)
        wav_bytes = self._encode_wav(wavef)
        dur_ms = int(round(wavef.shape[0] / SAMPLE_RATE * 1000.0))
        mem_end = _proc_mem_mb()
        return {
            "wav": wav_bytes,
            "durationMs": dur_ms,
            "sampleRate": SAMPLE_RATE,
            "channels": CHANNELS,
            "frames": total_frames,
            "voice": voice,
            "elapsedMs": int(round((time.time() - t0) * 1000)),
            "genDiag": gen_diags,
            "memStartMb": mem_start,
            "memEndMb": mem_end,
        }

    def _resolve_voice(self, voice_path: str | None):
        """音色解析（参考音色编码 缓存命中 / 回退内置声线）。"""
        voice_info = {"path": voice_path or "", "fallback": False, "reason": "", "voiceId": ""}
        prompt_codes = None
        if voice_path:
            try:
                p = os.path.abspath(voice_path)
                if not os.path.isfile(p):
                    raise FileNotFoundError(f"音色文件不存在：{p}")
                prompt_codes = self.encode_reference(p)
                if not prompt_codes:
                    raise ValueError("参考音色编码为空")
                voice_info["path"] = p
            except Exception as e:
                voice_info["fallback"] = True
                voice_info["reason"] = f"参考音色不可用（{e}），回退到模型默认内置声线"
                self.log(voice_info["reason"])
        if prompt_codes is None:
            codes, name = self.builtin_voice_codes(0)
            if codes is None:
                raise RuntimeError("没有可用的参考音色，且模型 manifest 没有内置声线")
            prompt_codes = codes
            if not voice_info["fallback"]:
                voice_info["fallback"] = True
                voice_info["reason"] = "未提供参考音色，使用模型默认内置声线"
                self.log(voice_info["reason"])
            voice_info["voiceId"] = name
        return voice_info, prompt_codes

    @staticmethod
    def _postprocess(wavef: np.ndarray, speed: float, volume: float) -> np.ndarray:
        """音量→语速→防削波（对单段或整段都一样）。"""
        vol = float(np.clip(volume if volume is not None else 1.0, 0.0, 1.0))
        if vol != 1.0:
            wavef = wavef * vol
        sp = float(np.clip(speed if speed is not None else 1.0, 0.5, 2.0))
        wavef = _wsola_time_stretch(wavef, sp, SAMPLE_RATE)
        peak = float(np.max(np.abs(wavef))) if wavef.size else 0.0
        if peak > 0.98:
            wavef = wavef * (0.98 / peak)
        return wavef.astype(np.float32)

    @staticmethod
    def _encode_wav(wavef: np.ndarray) -> bytes:
        pcm = np.round(wavef * 32767.0).astype("<i2")
        return _encode_wav_pcm16(pcm, SAMPLE_RATE, CHANNELS)

    def iter_sentences(self, text: str, voice_path: str | None = None, speed: float = 1.0,
                       volume: float = 1.0, max_new_frames: int | None = None, seed: int | None = None):
        """2026-12-17 联调退修（猫猫 #1502 第 4 条）：分句流式合成。

        先按自然句末（。！？；.!?; 与换行）切成「自然短句」，逐句合成并 yield：
            {"index": i, "text": 本句文本, "wav": 本句 WAV 字节, "durationMs": 本句毫秒,
             "sampleRate", "channels", "frames": 本句帧数, "voice": {...}, "isLast": bool,
             "elapsedMs": 自开始到本句完成}
        第一句一合成完就产出 → 调用方可先播第一句，余句后台继续生成。
        整段很长且单句 token 超限时，该句内部再按 split_text 切子块拼成一个句子音频（仍作为同一句产出）。
        """
        import re as _re
        t0 = time.time()
        voice, prompt_codes = self._resolve_voice(voice_path)
        prepared = self._prepare_text(text)
        # 自然短句切分：保留句末标点
        parts = [p.strip() for p in _re.split(r"(?<=[。！？；!?;])|\n+", prepared) if p and p.strip()]
        if not parts:
            parts = [prepared]
        # 单句过长（> 75 token）再按子块合成，但拼回同一 chunk 输出
        sentences = []
        for p in parts:
            sub = self.split_text(p, max_tokens=75)
            sentences.append((p, sub))
        total_frames = 0
        for si, (whole, sub) in enumerate(sentences):
            all_wav = []
            for k, chunk in enumerate(sub):
                ids = self.encode_text(chunk)
                frames = self.generate_frames(prompt_codes, ids, max_new_frames=max_new_frames, seed=seed if (si == 0 and k == 0) else None)
                total_frames += len(frames)
                audio = self.decode_frames(frames)
                if audio.shape[0] == 0:
                    continue
                audio = self._trim_head_silence(audio)
                all_wav.append(audio)
                if k < len(sub) - 1:
                    gap = int(SAMPLE_RATE * 0.12)
                    all_wav.append(np.zeros((gap, CHANNELS), dtype=np.float32))
            if not all_wav:
                continue
            wavef = np.concatenate(all_wav, axis=0).astype(np.float32)
            wavef = self._postprocess(wavef, speed, volume)
            wav_bytes = self._encode_wav(wavef)
            dur_ms = int(round(wavef.shape[0] / SAMPLE_RATE * 1000.0))
            yield {
                "index": si,
                "text": whole,
                "wav": wav_bytes,
                "durationMs": dur_ms,
                "sampleRate": SAMPLE_RATE,
                "channels": CHANNELS,
                "frames": total_frames,
                "voice": voice,
                "isLast": si == len(sentences) - 1,
                "elapsedMs": int(round((time.time() - t0) * 1000)),
            }

    @staticmethod
    def _trim_head_silence(audio: np.ndarray, thresh: float = 0.003, keep_s: float = 0.05) -> np.ndarray:
        """只裁开头长静音（保留 keep_s），不动结尾（结尾的尾音/停顿是自然的）。"""
        if audio.shape[0] == 0:
            return audio
        mono = np.abs(audio).mean(axis=1)
        above = np.where(mono > thresh)[0]
        if above.size == 0:
            return audio
        start = max(0, int(above[0] - keep_s * SAMPLE_RATE))
        if start <= int(0.02 * SAMPLE_RATE):
            return audio
        return audio[start:]


def _encode_wav_pcm16(pcm: np.ndarray, sr: int, channels: int) -> bytes:
    """手工拼 RIFF/WAVE PCM16（不依赖 wave 模块的通道参数写法，跨平台稳定）。"""
    data = pcm.astype("<i2").tobytes()
    block_align = channels * 2
    byte_rate = sr * block_align
    hdr = b"RIFF" + (36 + len(data)).to_bytes(4, "little") + b"WAVE"
    hdr += b"fmt " + (16).to_bytes(4, "little") + (1).to_bytes(2, "little") + channels.to_bytes(2, "little")
    hdr += sr.to_bytes(4, "little") + byte_rate.to_bytes(4, "little") + block_align.to_bytes(2, "little") + (16).to_bytes(2, "little")
    hdr += b"data" + len(data).to_bytes(4, "little")
    return hdr + data
