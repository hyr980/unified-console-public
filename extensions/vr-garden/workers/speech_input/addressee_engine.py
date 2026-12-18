"""常驻受话人判定引擎：纯 ONNX `Qwen3-0.6B-ONNX`（`model_int8.onnx`，CPU，0 PyTorch，0 transformers）。

职责：
  - 挂在 `speech_input` 进程内随启动常驻（不另起第 4 个进程），由 `GARDEN_ADDRESSEE_ONNX=1|0` 控制（默认 1）。
  - 接收当前在场成员（`id` + UC 成员卡正式名 `name` + 可选距离 `distanceM`）、玩家注视对象、近期对话对象与玩家原话。
  - 关闭 Qwen3 思考（`/no_think` + 预填充空 `<think>\n\n</think>\n`），仅生成极短 JSON 目标 ID 数组
    （如 `["fish"]` / `["all"]` / `[]`），重点区分“呼叫某人”与“谈论某人”（如“大肥鱼，你去叫一下猫猫”→仅 `["fish"]`）。
  - 按 `sess.get_inputs()` / `sess.get_outputs()` 动态自适应 `input_ids`、`attention_mask`、`position_ids`
    与 `past_key_values.{i}.{key|value}`，无需硬编码具体导出版的张量签名。
  - 模型缺失或加载失败时不阻断 ASR，只记日志并由调用方安全降级回规则。
"""

from __future__ import annotations

import json
import os
import re
import threading
import time

import numpy as np


_SYSTEM_PROMPT = (
    "判断玩家这句话是在对哪个在场角色说话（谁应该回应）。"
    "注意区分“呼叫某人”与“提到/谈论某人”（如让A去找B、向A谈论B，受话人是A不是B）。"
    "明确排除某人（不要/除了）时排除该角色；对大家发动作指令输出 all；未点名优先注视对象其次近期对象；自言自语输出 none。"
    "只输出角色 id（多个用英文逗号隔开）、all 或 none，严禁输出其他文字。"
)


def _ort_dtype_to_np(ort_type: str):
    t = (ort_type or "").lower()
    if "float16" in t:
        return np.float16
    if "int64" in t:
        return np.int64
    if "int32" in t:
        return np.int32
    if "bool" in t:
        return np.bool_
    return np.float32


def _parse_kv_spec(sess, config: dict) -> tuple[list[tuple[str, str, int, int, object]], dict[str, str]]:
    """从 ONNX 输入/输出动态解析 KV cache 规格。

    返回:
      - kv_inputs: [(input_name, present_output_name, num_kv_heads, head_dim, np_dtype), ...]
      - out_index: {output_name: output_idx}
    """
    out_names = [o.name for o in sess.get_outputs()]
    out_set = set(out_names)
    cfg_heads = int(config.get("num_key_value_heads") or 8)
    cfg_head_dim = int(config.get("head_dim") or 128)

    kv_inputs = []
    for inp in sess.get_inputs():
        name = inp.name
        if not name.startswith("past_key_values."):
            continue
        # 常见导出名：past_key_values.0.key → present.0.key
        present_name = name.replace("past_key_values.", "present.", 1)
        if present_name not in out_set:
            # 备选：输出同名
            present_name = name if name in out_set else ""
        shape = list(inp.shape or [])
        n_heads = shape[1] if len(shape) >= 4 and isinstance(shape[1], int) and shape[1] > 0 else cfg_heads
        head_dim = shape[3] if len(shape) >= 4 and isinstance(shape[3], int) and shape[3] > 0 else cfg_head_dim
        kv_inputs.append((name, present_name, int(n_heads), int(head_dim), _ort_dtype_to_np(inp.type)))
    return kv_inputs, {n: i for i, n in enumerate(out_names)}


def _extract_target_list(raw_text: str, valid_ids: set[str], name_to_id: dict[str, str] | None = None) -> list[str]:
    """从模型短输出中稳健提取目标 ID 列表（兼容 JSON 数组、逗号分隔 id、all/none）。"""
    s = (raw_text or "").strip()
    s = re.sub(r"<think>.*?</think>", "", s, flags=re.DOTALL).strip()
    if not s:
        return []
    low = s.lower()
    if low in ("none", "[]", "无", "无人", "null"):
        return []
    if low in ("all", '["all"]', "[all]", "全体", "大家"):
        return ["all"]

    # 优先尝试 JSON 数组
    m = re.search(r"\[[^\]]*\]", s, flags=re.DOTALL)
    items: list[str] = []
    if m:
        cand = m.group(0)
        try:
            parsed = json.loads(cand)
            if isinstance(parsed, list):
                items = [str(x).strip() for x in parsed if isinstance(x, str)]
        except Exception:
            items = [x.strip(" \"'[]") for x in cand.strip("[]").split(",")]
    else:
        items = [x.strip(" \"'[]。.") for x in re.split(r"[,，、\s]+", s)]

    out: list[str] = []
    n2i = name_to_id or {}
    for t in items:
        if not t:
            continue
        tl = t.lower()
        if tl == "none":
            continue
        if tl == "all":
            return ["all"]
        if t in valid_ids:
            if t not in out:
                out.append(t)
        elif tl in {v.lower() for v in valid_ids}:
            for v in valid_ids:
                if v.lower() == tl and v not in out:
                    out.append(v)
        elif t in n2i and n2i[t] not in out:
            out.append(n2i[t])
    return out


class AddresseeEngine:
    """常驻 Qwen3-0.6B-ONNX（CPU int8）受话人推理引擎。"""

    def __init__(self, model_dir: str, threads: int = 4, log=None):
        self.model_dir = os.path.abspath(model_dir)
        self.threads = max(1, int(threads))
        self.log = log or (lambda *_a, **_k: None)
        self.sess = None
        self.tokenizer = None
        self.error: str | None = None
        self.model_path: str | None = None
        self._lock = threading.Lock()
        self._input_names: set[str] = set()
        self._logits_out_idx: int = 0
        self._kv_inputs: list[tuple[str, str, int, int, object]] = []
        self._out_index: dict[str, int] = {}
        self._eos_ids: set[int] = {151645, 151643}  # Qwen3 默认 <|im_end|>, <|endoftext|>
        self._load()

    def _find_onnx_file(self) -> str:
        cands = [
            os.path.join(self.model_dir, "onnx", "model_int8.onnx"),
            os.path.join(self.model_dir, "model_int8.onnx"),
            os.path.join(self.model_dir, "onnx", "model_q4.onnx"),
            os.path.join(self.model_dir, "onnx", "model.onnx"),
            os.path.join(self.model_dir, "model.onnx"),
        ]
        for p in cands:
            if os.path.isfile(p):
                return p
        raise FileNotFoundError(f"在 {self.model_dir} 下找不到 Qwen3-0.6B ONNX 权重（期望 onnx/model_int8.onnx）")

    def _find_tokenizer_file(self) -> str:
        for p in (
            os.path.join(self.model_dir, "tokenizer.json"),
            os.path.join(self.model_dir, "tokenizer", "tokenizer.json"),
        ):
            if os.path.isfile(p):
                return p
        raise FileNotFoundError(f"在 {self.model_dir} 下找不到 tokenizer.json")

    def _load(self):
        try:
            import onnxruntime as ort
            from tokenizers import Tokenizer

            t0 = time.time()
            model_path = self._find_onnx_file()
            tok_path = self._find_tokenizer_file()

            config = {}
            cfg_path = os.path.join(self.model_dir, "config.json")
            if os.path.isfile(cfg_path):
                with open(cfg_path, "r", encoding="utf-8") as f:
                    config = json.load(f)

            eos = config.get("eos_token_id")
            if isinstance(eos, int):
                self._eos_ids.add(eos)
            elif isinstance(eos, list):
                for x in eos:
                    if isinstance(x, int):
                        self._eos_ids.add(x)

            tok = Tokenizer.from_file(tok_path)
            for sp in ("<|im_end|>", "<|endoftext|>"):
                tid = tok.token_to_id(sp)
                if tid is not None:
                    self._eos_ids.add(int(tid))

            so = ort.SessionOptions()
            so.intra_op_num_threads = self.threads
            so.inter_op_num_threads = 1
            so.enable_cpu_mem_arena = False
            so.enable_mem_pattern = False
            sess = ort.InferenceSession(model_path, sess_options=so, providers=["CPUExecutionProvider"])

            self._input_names = {i.name for i in sess.get_inputs()}
            self._kv_inputs, self._out_index = _parse_kv_spec(sess, config)
            self._logits_out_idx = self._out_index.get("logits", 0)
            self.sess = sess
            self.tokenizer = tok
            self.model_path = model_path
            self.log(
                f"Qwen3 addressee ONNX ready in {time.time() - t0:.2f}s "
                f"({os.path.basename(model_path)}, kv_tensors={len(self._kv_inputs)}, threads={self.threads})"
            )
        except Exception as e:
            self.sess = None
            self.tokenizer = None
            self.error = f"{type(e).__name__}: {e}"
            self.log("Qwen3 addressee ONNX load failed (降级回规则): " + self.error)

    @property
    def ready(self) -> bool:
        return self.sess is not None and self.tokenizer is not None

    def _build_prompt(self, req: dict) -> tuple[str, set[str], dict[str, str]]:
        text = str(req.get("text") or "").strip()
        members = req.get("members") or []
        gaze = req.get("gaze")
        recent = req.get("recent")

        lines = ["在场角色："]
        valid_ids: set[str] = set()
        name_to_id: dict[str, str] = {}
        for m in members:
            if not isinstance(m, dict):
                continue
            mid = str(m.get("id") or "").strip()
            if not mid:
                continue
            valid_ids.add(mid)
            name = str(m.get("displayName") or m.get("name") or mid).strip()
            name_to_id[name] = mid
            dist = m.get("distanceM")
            if isinstance(dist, (int, float)):
                lines.append(f"- {mid}（名字：{name}，距离：{dist:.1f}m）")
            else:
                lines.append(f"- {mid}（名字：{name}）")
        lines.append(f"注视：{gaze or '无'}")
        lines.append(f"近期对话：{recent or '无'}")
        lines.append(f"玩家说：「{text}」")
        lines.append("受话人 id（仅输出 id/all/none）： /no_think")
        user_content = "\n".join(lines)

        prompt = (
            f"<|im_start|>system\n{_SYSTEM_PROMPT}<|im_end|>\n"
            f"<|im_start|>user\n{user_content}<|im_end|>\n"
            f"<|im_start|>assistant\n<think>\n\n</think>\n"
        )
        return prompt, valid_ids, name_to_id

    def resolve(self, req: dict) -> dict:
        if not self.ready:
            raise RuntimeError(f"受话人模型不可用：{self.error}")
        t0 = time.time()
        prompt, valid_ids, name_to_id = self._build_prompt(req)
        if not valid_ids:
            return {"targets": [], "raw": "none", "tokens": 0, "ms": 0}

        max_new = int(req.get("maxNewTokens") or 16)
        max_new = max(4, min(64, max_new))

        enc = self.tokenizer.encode(prompt)
        prompt_ids = list(enc.ids)
        if not prompt_ids:
            return {"targets": [], "raw": "none", "tokens": 0, "ms": 0}

        with self._lock:
            generated = self._greedy_generate(prompt_ids, max_new)

        raw = self.tokenizer.decode(generated, skip_special_tokens=True).strip()
        targets = _extract_target_list(raw, valid_ids, name_to_id)
        return {
            "targets": targets,
            "raw": raw,
            "tokens": len(generated),
            "ms": int(round((time.time() - t0) * 1000)),
        }

    def _greedy_generate(self, prompt_ids: list[int], max_new_tokens: int) -> list[int]:
        use_kv = len(self._kv_inputs) > 0 and all(p for _, p, _, _, _ in self._kv_inputs)
        generated: list[int] = []

        if use_kv:
            # 初始空 KV cache: [1, num_kv_heads, 0, head_dim]
            past: dict[str, np.ndarray] = {}
            for in_name, _out_name, n_heads, head_dim, np_dtype in self._kv_inputs:
                past[in_name] = np.zeros((1, n_heads, 0, head_dim), dtype=np_dtype)

            cur_ids = np.asarray([prompt_ids], dtype=np.int64)
            past_len = 0
            for _step in range(max_new_tokens):
                seq_len = int(cur_ids.shape[1])
                total_len = past_len + seq_len
                feeds: dict[str, np.ndarray] = {}
                if "input_ids" in self._input_names:
                    feeds["input_ids"] = cur_ids
                if "attention_mask" in self._input_names:
                    feeds["attention_mask"] = np.ones((1, total_len), dtype=np.int64)
                if "position_ids" in self._input_names:
                    feeds["position_ids"] = np.arange(past_len, total_len, dtype=np.int64).reshape(1, seq_len)
                feeds.update(past)

                outputs = self.sess.run(None, feeds)
                logits = outputs[self._logits_out_idx]
                next_id = int(np.argmax(logits[0, -1, :]))
                if next_id in self._eos_ids:
                    break
                generated.append(next_id)

                # 提前遇到闭合 `]` 即可停止，省掉多余解码步
                if "]" in self.tokenizer.decode([next_id], skip_special_tokens=True):
                    break

                # 更新 KV cache
                new_past: dict[str, np.ndarray] = {}
                for in_name, out_name, _h, _d, _dt in self._kv_inputs:
                    new_past[in_name] = outputs[self._out_index[out_name]]
                past = new_past
                past_len = total_len
                cur_ids = np.asarray([[next_id]], dtype=np.int64)
        else:
            # 无 KV cache 兜底路径（整段重算）
            seq = list(prompt_ids)
            for _step in range(max_new_tokens):
                cur_ids = np.asarray([seq], dtype=np.int64)
                total_len = len(seq)
                feeds = {}
                if "input_ids" in self._input_names:
                    feeds["input_ids"] = cur_ids
                if "attention_mask" in self._input_names:
                    feeds["attention_mask"] = np.ones((1, total_len), dtype=np.int64)
                if "position_ids" in self._input_names:
                    feeds["position_ids"] = np.arange(0, total_len, dtype=np.int64).reshape(1, total_len)
                outputs = self.sess.run(None, feeds)
                logits = outputs[self._logits_out_idx]
                next_id = int(np.argmax(logits[0, -1, :]))
                if next_id in self._eos_ids:
                    break
                generated.append(next_id)
                seq.append(next_id)
                if "]" in self.tokenizer.decode([next_id], skip_special_tokens=True):
                    break

        return generated
