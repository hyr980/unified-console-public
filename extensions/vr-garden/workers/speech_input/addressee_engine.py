"""常驻受话人分类器（MiniRBT v12 rbt6 ONNX INT8，CPU，0 torch，随 speech_input 进程常驻）。

职责：
  - 基于冻结的 `minirbt_addressee_v11` 目录权重（现为 v12.7 rbt6；`hfl/minirbt-h256` 微调，Apache-2.0），
    仅用 `onnxruntime` + `tokenizers` + `numpy` 做 CPU 推理；
  - 仅判玩家说话开头 `text[:max_chars]`（默认 16 字）；
  - 只对成员显示名打分，重名不选，空目标不回退。显式空听众列表表示无人可听。
  - 权重缺失或加载失败时安全降级（`ready=False`），绝不阻断 ASR/E2V 主链路。
"""

from __future__ import annotations

import json
import os
import threading
import time

import numpy as np


class AddresseeEngine:
    """常驻 MiniRBT v12（CPU int8）受话人分类引擎。

    v12 模块 B（P0）开关：环境变量 GARDEN_ADDRESSEE_V12 默认 1（置 0 关闭）
      - 句首动态纠偏（name_normalizer: 英文缩写合并 / 口语音译 / 中文同音纠偏）；
      - 成员多称呼 aliases（对 displayName+aliases 分别打分，同一 id 取最高分；重名跨全部称呼判定）；
      - 关掉时行为与 v11 完全一致（只对 displayName 打分）。
    """

    def __init__(self, model_dir: str, threads: int = 4, log=None):
        self.model_dir = os.path.abspath(model_dir)
        self.threads = max(1, int(threads or 4))
        self.log = log or (lambda *_a, **_k: None)
        self.sess = None
        self.tokenizer = None
        self.error: str | None = None
        self.model_path: str | None = None
        self._lock = threading.Lock()
        self.threshold = 0.94
        self.max_len = 64
        self.max_chars = 16
        # 2026-12-21 正式切版：v12 路径默认启用（name_normalizer 纠偏 + aliases 多称呼）；
        # 仍保留 GARDEN_ADDRESSEE_V12=0 作为显式关闭开关。
        self.v12_enabled = str(os.environ.get("GARDEN_ADDRESSEE_V12", "1")).strip().lower() in ("1", "true", "yes", "on")
        self._norm = None
        self._load()
        if self.v12_enabled:
            try:
                import name_normalizer as _nn
                self._norm = _nn
            except Exception as e:  # noqa: BLE001
                self.v12_enabled = False
                self.log(f"name_normalizer 不可用，v12 纠偏关闭：{e}")

    def _load(self):
        t0 = time.time()
        try:
            import onnxruntime as ort
            from tokenizers import Tokenizer

            cfg_path = os.path.join(self.model_dir, "config.json")
            with open(cfg_path, "r", encoding="utf-8") as f:
                cfg = json.load(f)
            if "threshold_all" in cfg or "all_candidate" in cfg or not cfg.get("scope", "").startswith("named_single_or_multi_only"):
                raise ValueError("必须使用仅点名版模型")
            self.threshold = float(cfg.get("threshold", self.threshold))
            self.max_len = int(cfg.get("max_len", self.max_len))
            self.max_chars = int(cfg.get("max_chars", self.max_chars))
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
                f"MiniRBT v12 addressee ONNX ready in {time.time() - t0:.2f}s "
                f"(model={os.path.basename(onnx_path)}, thr={self.threshold}, "
                f"max_chars={self.max_chars}, threads={self.threads})"
            )
        except Exception as e:
            self.sess = None
            self.tokenizer = None
            self.error = f"{type(e).__name__}: {e}"
            self.log("MiniRBT v12 addressee ONNX load failed (降级回规则): " + self.error)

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
        members: list[dict] = []
        seen_ids: set[str] = set()
        for m in raw_members:
            if not isinstance(m, dict):
                continue
            mid = str(m.get("id") or "").strip()
            if not mid or mid in seen_ids:
                continue
            seen_ids.add(mid)
            dname = str(m.get("displayName") or m.get("name") or m.get("nick") or mid).strip() or mid
            aliases = []
            raw_aliases = m.get("aliases")
            if isinstance(raw_aliases, list):
                for a in raw_aliases:
                    a = str(a or "").strip()
                    if a and a != dname and a not in aliases:
                        aliases.append(a)
            members.append({"id": mid, "displayName": dname, "aliases": aliases})

        audible_raw = req.get("audible")
        audible_list = (
            [str(x).strip() for x in audible_raw if isinstance(x, str) and str(x).strip()]
            if isinstance(audible_raw, list)
            else None
        )

        if not text or not members:
            return {
                "targets": [],
                "scores": {},
                "ms": int(round((time.perf_counter() - t0) * 1000)),
                "reason": "empty_input",
            }

        prefix = text[: self.max_chars]
        if self.v12_enabled and self._norm is not None:
            return self._resolve_v12(text, prefix, members, audible_list, t0)

        # 严格对齐 minirbt_addressee_v11/addr_engine.py：输入对顺序为 (text[:16], candidate)。
        pairs = [(prefix, m["displayName"]) for m in members]
        probs = self._score_pairs(pairs)

        scores = {m["id"]: round(p, 4) for m, p in zip(members, probs)}

        allowed = set(audible_list) if audible_list is not None else None
        name_counts: dict[str, int] = {}
        for m in members:
            nm = m["displayName"].casefold()
            name_counts[nm] = name_counts.get(nm, 0) + 1
        raw_hits = [m for m, p in zip(members, probs) if p >= self.threshold]
        dup_hits = [m["id"] for m in raw_hits if name_counts[m["displayName"].casefold()] > 1]
        unique_hits = [m["id"] for m in raw_hits if name_counts[m["displayName"].casefold()] == 1]
        if allowed is not None:
            targets = [mid for mid in unique_hits if mid in allowed]
        else:
            targets = unique_hits
        if targets:
            reason = f"minirbt_v11:direct({','.join(targets)})"
        elif dup_hits:
            reason = f"minirbt_v11:duplicate_display_name({','.join(dup_hits)})"
        elif unique_hits:
            reason = f"minirbt_v11:inaudible({','.join(unique_hits)})"
        else:
            reason = f"minirbt_v11:empty"

        elapsed_ms = int(round((time.perf_counter() - t0) * 1000))
        return {
            "targets": targets,
            "scores": scores,
            "ms": elapsed_ms,
            "reason": reason,
        }

    def _resolve_v12(self, text, prefix, members, audible_list, t0):
        """v12 模块 B：句首动态纠偏 + aliases 多称呼打分（同一 id 取最高分）。"""
        norm = self._norm.normalize_prefix(text, members, self.max_chars)
        nprefix = norm.get("normalized_prefix") or prefix
        # 对每个成员的全部称呼（displayName + aliases）打分，取该 id 的最高分
        pairs = []
        owner = []  # 每对对应的 member id 与称呼
        for m in members:
            names = [m["displayName"]] + list(m.get("aliases") or [])
            for nm in names:
                pairs.append((nprefix, nm))
                owner.append((m["id"], nm))
        probs = self._score_pairs(pairs) if pairs else []
        best = {}  # id -> (score, name)
        for (mid, nm), p in zip(owner, probs):
            cur = best.get(mid)
            if cur is None or p > cur[0]:
                best[mid] = (p, nm)
        scores = {m["id"]: round(best.get(m["id"], (0.0, ""))[0], 4) for m in members}
        # 重名跨全部称呼判定：任一称呼归属多个不同 id 时该称呼不触发
        name_owner: dict[str, set] = {}
        for m in members:
            for nm in [m["displayName"]] + list(m.get("aliases") or []):
                name_owner.setdefault(nm.casefold(), set()).add(m["id"])
        allowed = set(audible_list) if audible_list is not None else None
        raw_hits = [m for m in members if best.get(m["id"], (0.0, ""))[0] >= self.threshold]
        dup_hits, unique_hits = [], []
        for m in raw_hits:
            _, hit_name = best[m["id"]]
            if len(name_owner.get(hit_name.casefold(), set())) > 1:
                dup_hits.append(m["id"])
            else:
                unique_hits.append(m["id"])
        targets = [mid for mid in unique_hits if allowed is None or mid in allowed]
        tag = "minirbt_v12"
        if targets:
            reason = f"{tag}:direct({','.join(targets)})"
        elif dup_hits:
            reason = f"{tag}:duplicate_name({','.join(dup_hits)})"
        elif unique_hits:
            reason = f"{tag}:inaudible({','.join(unique_hits)})"
        else:
            reason = f"{tag}:empty"
        elapsed_ms = int(round((time.perf_counter() - t0) * 1000))
        return {
            "targets": targets,
            "scores": scores,
            "ms": elapsed_ms,
            "reason": reason,
            "normalizedPrefix": nprefix,
            "normalizedChanges": norm.get("changes") or [],
        }
