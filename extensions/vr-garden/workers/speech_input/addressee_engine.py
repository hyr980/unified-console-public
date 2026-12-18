"""常驻受话人分类器（MiniRBT v3 ONNX INT8，CPU，0 torch，随 speech_input 进程常驻）。

职责：
  - 基于冻结的 `minirbt_addressee_v3`（`hfl/minirbt-h256` 微调，Apache-2.0），
    仅用 `onnxruntime` + `tokenizers` + `numpy` 做 CPU 推理；
  - 仅判玩家说话开头 `text[:max_chars]`（默认 16 字）；
  - 动态读取 UC 成员卡显示名（空则回退 id）+ `all_candidate`（默认「全体」），不做硬编码角色名表；
  - 阈值与截断参数从 `config.json` 读取（默认 `threshold=0.78`, `threshold_all=0.3`, `max_len=64`, `max_chars=16`）；
  - 成员显示名重名时返回空目标，交由上层安全回退注视/上下文路由；
  - 按 `audible` 过滤输出（`audible` 为空/未提供时不过滤）；
  - 权重缺失或加载失败时安全降级（`ready=False`），绝不阻断 ASR/E2V 主链路。
"""

from __future__ import annotations

import json
import os
import threading
import time

import numpy as np


class AddresseeEngine:
    """常驻 MiniRBT v3（CPU int8）受话人分类引擎。"""

    def __init__(self, model_dir: str, threads: int = 4, log=None):
        self.model_dir = os.path.abspath(model_dir)
        self.threads = max(1, int(threads or 4))
        self.log = log or (lambda *_a, **_k: None)
        self.sess = None
        self.tokenizer = None
        self.error: str | None = None
        self.model_path: str | None = None
        self._lock = threading.Lock()
        self.threshold = 0.78
        self.threshold_all = 0.30
        self.max_len = 64
        self.max_chars = 16
        self.all_candidate = "全体"
        self._load()

    def _load(self):
        t0 = time.time()
        try:
            import onnxruntime as ort
            from tokenizers import Tokenizer

            cfg_path = os.path.join(self.model_dir, "config.json")
            if os.path.isfile(cfg_path):
                with open(cfg_path, "r", encoding="utf-8") as f:
                    cfg = json.load(f)
                self.threshold = float(cfg.get("threshold", self.threshold))
                self.threshold_all = float(cfg.get("threshold_all", self.threshold_all))
                self.max_len = int(cfg.get("max_len", self.max_len))
                self.max_chars = int(cfg.get("max_chars", self.max_chars))
                self.all_candidate = str(cfg.get("all_candidate", self.all_candidate) or "全体")

            onnx_path = os.path.join(self.model_dir, "model_int8.onnx")
            if not os.path.isfile(onnx_path):
                alt = os.path.join(self.model_dir, "model.onnx")
                if os.path.isfile(alt):
                    onnx_path = alt
                else:
                    raise FileNotFoundError(
                        f"在 {self.model_dir} 下未找到 model_int8.onnx 或 model.onnx"
                    )

            tok_path = os.path.join(self.model_dir, "tokenizer.json")
            if not os.path.isfile(tok_path):
                raise FileNotFoundError(f"在 {self.model_dir} 下未找到 tokenizer.json")

            tok = Tokenizer.from_file(tok_path)
            tok.enable_truncation(max_length=self.max_len)
            tok.enable_padding(pad_id=0, pad_token="[PAD]")

            so = ort.SessionOptions()
            so.intra_op_num_threads = self.threads
            so.inter_op_num_threads = 1
            so.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL

            self.sess = ort.InferenceSession(
                onnx_path, sess_options=so, providers=["CPUExecutionProvider"]
            )
            self.tokenizer = tok
            self.model_path = onnx_path
            self.log(
                f"MiniRBT v3 addressee ONNX ready in {time.time() - t0:.2f}s "
                f"(model={os.path.basename(onnx_path)}, thr={self.threshold}, "
                f"thr_all={self.threshold_all}, max_chars={self.max_chars}, threads={self.threads})"
            )
        except Exception as e:
            self.sess = None
            self.tokenizer = None
            self.error = f"{type(e).__name__}: {e}"
            self.log("MiniRBT v3 addressee ONNX load failed (降级回规则): " + self.error)

    @property
    def ready(self) -> bool:
        return self.sess is not None and self.tokenizer is not None

    def _score_pairs(self, pairs: list[tuple[str, str]]) -> list[float]:
        encs = self.tokenizer.encode_batch(pairs)
        input_ids = np.asarray([e.ids for e in encs], dtype=np.int64)
        attention_mask = np.asarray([e.attention_mask for e in encs], dtype=np.int64)
        token_type_ids = np.asarray([e.type_ids for e in encs], dtype=np.int64)
        with self._lock:
            logits = self.sess.run(
                ["logits"],
                {
                    "input_ids": input_ids,
                    "attention_mask": attention_mask,
                    "token_type_ids": token_type_ids,
                },
            )[0]
        shifted = logits - logits.max(axis=-1, keepdims=True)
        exps = np.exp(shifted)
        probs = exps / exps.sum(axis=-1, keepdims=True)
        return [float(p) for p in probs[:, 1].tolist()]

    def resolve(self, req: dict) -> dict:
        t0 = time.perf_counter()
        if not self.ready:
            raise RuntimeError(f"受话人模型不可用：{self.error}")

        text = str(req.get("text") or "").strip()
        raw_members = req.get("members") or []
        members: list[dict[str, str]] = []
        seen_ids: set[str] = set()
        for m in raw_members:
            if not isinstance(m, dict):
                continue
            mid = str(m.get("id") or "").strip()
            if not mid or mid in seen_ids:
                continue
            seen_ids.add(mid)
            dname = str(m.get("displayName") or m.get("name") or m.get("nick") or mid).strip() or mid
            members.append({"id": mid, "displayName": dname})

        audible_raw = req.get("audible")
        audible_list = (
            [str(x).strip() for x in audible_raw if isinstance(x, str) and str(x).strip()]
            if isinstance(audible_raw, list)
            else None
        )
        present_raw = req.get("present")
        present_list = (
            [str(x).strip() for x in present_raw if isinstance(x, str) and str(x).strip()]
            if isinstance(present_raw, list)
            else None
        )

        if not text or not members:
            return {
                "targets": [],
                "allExecute": False,
                "scores": {},
                "allScore": 0.0,
                "ms": int(round((time.perf_counter() - t0) * 1000)),
                "reason": "empty_input",
            }

        prefix = text[: self.max_chars]
        # 严格对齐 minirbt_addressee_v3/addr_engine.py：输入对顺序为 (text[:16], candidate)。
        pairs = [(prefix, m["displayName"]) for m in members] + [(prefix, self.all_candidate)]
        probs = self._score_pairs(pairs)

        scores = {m["id"]: round(p, 4) for m, p in zip(members, probs[:-1])}
        all_score = round(probs[-1], 4)

        allowed = set(audible_list) if audible_list is not None else None
        if all_score >= self.threshold_all:
            if allowed is not None:
                targets = [m["id"] for m in members if m["id"] in allowed]
            elif present_list is not None:
                targets = list(present_list)
            else:
                targets = [m["id"] for m in members]
            all_execute = True
            reason = f"minirbt_v3:all(all_score={all_score:.3f})"
        else:
            all_execute = False
            name_counts: dict[str, int] = {}
            for m in members:
                nm = m["displayName"].casefold()
                name_counts[nm] = name_counts.get(nm, 0) + 1
            raw_hits = [m for m, p in zip(members, probs[:-1]) if p >= self.threshold]
            dup_hits = [m["id"] for m in raw_hits if name_counts[m["displayName"].casefold()] > 1]
            unique_hits = [m["id"] for m in raw_hits if name_counts[m["displayName"].casefold()] == 1]
            if allowed is not None:
                targets = [mid for mid in unique_hits if mid in allowed]
            else:
                targets = unique_hits
            if targets:
                reason = f"minirbt_v3:direct({','.join(targets)})"
            elif dup_hits:
                reason = f"minirbt_v3:duplicate_display_name({','.join(dup_hits)})"
            elif unique_hits:
                reason = f"minirbt_v3:inaudible({','.join(unique_hits)})"
            else:
                reason = f"minirbt_v3:empty(all_score={all_score:.3f})"

        elapsed_ms = int(round((time.perf_counter() - t0) * 1000))
        return {
            "targets": targets,
            "allExecute": all_execute,
            "scores": scores,
            "allScore": all_score,
            "ms": elapsed_ms,
            "reason": reason,
        }
