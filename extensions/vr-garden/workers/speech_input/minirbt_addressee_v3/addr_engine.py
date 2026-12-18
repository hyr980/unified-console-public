"""Local ONNX inference for the fine-tuned MiniRBT addressee classifier (CPU, 0 torch).

Model files (in model dir):
  model_int8.onnx   dynamic-quantized INT8 classifier (inputs input_ids, attention_mask, token_type_ids -> logits[2])
  tokenizer.json    Bert WordPiece tokenizer (built from hfl/minirbt-h256 vocab.txt)
  config.json       {"threshold": float, "threshold_all": float, "max_len": 64, "max_chars": 16, "all_candidate": "全体"}

API:
  engine = AddresseeClassifier(model_dir)
  out = engine.resolve(text, members, audible=None)
    members: [{"id": "fish", "name": "大肥鱼"}, ...]  (display names come from UC member cards)
    audible: optional list of ids; targets filtered to audible; if None no filtering.
  out = {"targets": [...], "all_execute": bool, "scores": {id: p}, "all_score": p, "ms": float}
"""
from __future__ import annotations

import json
import os
import time

import numpy as np


class AddresseeClassifier:
    def __init__(self, model_dir: str, threads: int = 4):
        import onnxruntime as ort
        from tokenizers import Tokenizer

        self.model_dir = os.path.abspath(model_dir)
        cfg_path = os.path.join(self.model_dir, "config.json")
        with open(cfg_path, "r", encoding="utf-8") as f:
            self.cfg = json.load(f)
        self.threshold = float(self.cfg.get("threshold", 0.9))
        self.threshold_all = float(self.cfg.get("threshold_all", 0.5))
        self.max_len = int(self.cfg.get("max_len", 64))
        self.max_chars = int(self.cfg.get("max_chars", 16))
        self.all_candidate = str(self.cfg.get("all_candidate", "全体"))

        tok_path = os.path.join(self.model_dir, "tokenizer.json")
        self.tok = Tokenizer.from_file(tok_path)
        self.tok.enable_truncation(self.max_len)
        self.tok.enable_padding(pad_id=0, pad_token="[PAD]")

        so = ort.SessionOptions()
        so.intra_op_num_threads = max(1, int(threads))
        so.inter_op_num_threads = 1
        onnx_path = os.path.join(self.model_dir, "model_int8.onnx")
        if not os.path.isfile(onnx_path):
            onnx_path = os.path.join(self.model_dir, "model.onnx")
        self.sess = ort.InferenceSession(onnx_path, so, providers=["CPUExecutionProvider"])
        self.input_names = {i.name for i in self.sess.get_inputs()}
        self.onnx_path = onnx_path

    def _score_pairs(self, pairs):
        """pairs: list of (text16, candidate). Returns list of P(label=1)."""
        if not pairs:
            return []
        texts = [a for a, _ in pairs]
        cands = [b for _, b in pairs]
        encs = self.tok.encode_batch(list(zip(texts, cands)))
        ids = np.asarray([e.ids for e in encs], dtype=np.int64)
        mask = np.asarray([e.attention_mask for e in encs], dtype=np.int64)
        tt = np.asarray([e.type_ids for e in encs], dtype=np.int64)
        feeds = {"input_ids": ids, "attention_mask": mask}
        if "token_type_ids" in self.input_names:
            feeds["token_type_ids"] = tt
        logits = self.sess.run(None, feeds)[0]
        z = logits - logits.max(axis=1, keepdims=True)
        e = np.exp(z)
        return (e[:, 1] / e.sum(axis=1)).tolist()

    def resolve(self, text: str, members, audible=None, present=None):
        """text: full ASR transcript (only first max_chars chars are used)."""
        t0 = time.perf_counter()
        members = [m for m in (members or []) if str(m.get("id") or "").strip()]
        text16 = (text or "").strip()[: self.max_chars]
        if not members or not text16:
            return {"targets": [], "all_execute": False, "scores": {}, "all_score": 0.0,
                    "ms": (time.perf_counter() - t0) * 1000.0, "reason": "empty_input_or_members"}
        pairs = [(text16, str(m.get("name") or m["id"])) for m in members]
        pairs.append((text16, self.all_candidate))
        ps = self._score_pairs(pairs)
        member_scores = {m["id"]: ps[i] for i, m in enumerate(members)}
        all_score = ps[len(members)]
        allowed = set(audible) if audible is not None else None
        if all_score >= self.threshold_all:
            targets = [m["id"] for m in members if allowed is None or m["id"] in allowed]
            return {"targets": targets, "all_execute": True, "scores": member_scores, "all_score": all_score,
                    "ms": (time.perf_counter() - t0) * 1000.0, "reason": "all"}
        # duplicate display names cannot be disambiguated by text: never force-pick one of them
        name_counts = {}
        for m in members:
            nm = str(m.get("name") or m["id"]).strip().casefold()
            name_counts[nm] = name_counts.get(nm, 0) + 1
        targets = [m["id"] for m in members if member_scores[m["id"]] >= self.threshold
                   and (allowed is None or m["id"] in allowed)
                   and name_counts[str(m.get("name") or m["id"]).strip().casefold()] == 1]
        return {"targets": targets, "all_execute": False, "scores": member_scores, "all_score": all_score,
                "ms": (time.perf_counter() - t0) * 1000.0, "reason": "members" if targets else "none"}


if __name__ == "__main__":
    import argparse, sys
    ap = argparse.ArgumentParser()
    ap.add_argument("model_dir")
    ap.add_argument("--text", required=True)
    ap.add_argument("--members", required=True, help='JSON: [{"id":"fish","name":"大肥鱼"},...]')
    args = ap.parse_args()
    eng = AddresseeClassifier(args.model_dir)
    res = eng.resolve(args.text, json.loads(args.members))
    print(json.dumps(res, ensure_ascii=False, indent=1))
