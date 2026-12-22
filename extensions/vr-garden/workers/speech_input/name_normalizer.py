#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""模块 B（P0）：ASR -> Addressee 句首动态纠偏 + 成员多称呼(aliases)。

设计原则（见 V12_TRAINING_AND_FIX_PLAN.md 模块 B）：
  - 只作用于送入受话人分类器的 prefix 副本；**不修改**原始展示给用户的 ASR 文本。
  - 完全由运行时 members 驱动，不写死角色名。
  - 英文缩写成员名（2-5 位 ASCII 字母，如 GPT）：
      合并被 ASR 拆散的字母空格/点号/短横线：`G P T` / `g.p.t.` / `g-p-t` -> `GPT`
      （仅当紧邻前后不是连续英文字母/数字，避免破坏 ChatGPT / GPT4o / HTTP）
      极窄口语音译：`吉皮提` / `鸡皮踢` -> `GPT`（只在成员显示名/别名为 GPT 时启用）
  - 中文成员名动态拼音同音纠偏（忽略声调）：
      在 text[:max_chars] 窗口内对成员显示名/别名做等长滑窗匹配；
      只纠正「精确同音」，并带常见词防误伤（命中黑名单词不替换）。
  - 受控近音（可选，默认关闭；仅 l/n、平翘舌、前后鼻音等），并带防御：常见词不替换、
      过短(<3字)名字不做近音替换，只做精确同音。

零重依赖：优先用 pypinyin；缺库时降级为内置小拼音表（不阻断）。
"""

from __future__ import annotations

import re

try:  # 可选纯 Python 依赖（不占 CPU/GPU 资源）
    from pypinyin import Style, lazy_pinyin

    _HAS_PYPINYIN = True
except Exception:  # noqa: BLE001
    _HAS_PYPINYIN = False
    Style = None
    lazy_pinyin = None

# 内置小拼音表（pypinyin 缺失时的降级；只覆盖常用字与角色名常用字）
_FALLBACK_PINYIN = {
    # 角色名常用字
    "大": "da", "肥": "fei", "鱼": "yu", "猫": "mao", "龙": "long", "娘": "niang",
    "羊": "yang", "鸟": "niao", "江": "jiang", "文": "wen", "阳": "yang", "额": "e",
    "啄": "zhuo", "飞": "fei", "宇": "yu", "毛": "mao", "玉": "yu", "度": "du",
    "姑": "gu", "张": "zhang", "老": "lao", "荣": "rong", "奴": "nu", "某": "mou",
    "萌": "meng", "小": "xiao", "阿": "a", "黑": "hei", "白": "bai", "青": "qing",
    "红": "hong", "蓝": "lan", "绿": "lv", "黄": "huang", "紫": "zi", "星": "xing",
    "月": "yue", "日": "ri", "风": "feng", "雨": "yu", "雪": "xue", "云": "yun",
    "山": "shan", "水": "shui", "火": "huo", "木": "mu", "金": "jin", "土": "tu",
    "你": "ni", "我": "wo", "他": "ta", "她": "ta", "们": "men", "好": "hao",
    "过": "guo", "来": "lai", "去": "qu", "看": "kan", "听": "ting", "说": "shuo",
    "帮": "bang", "请": "qing", "问": "wen", "这": "zhe", "那": "na", "个": "ge",
    "岁": "sui", "年": "nian", "成": "cheng", "长": "chang", "平": "ping", "安": "an",
    "乐": "le", "可": "ke", "心": "xin", "语": "yu", "言": "yan", "书": "shu",
    "画": "hua", "歌": "ge", "诗": "shi", "琴": "qin", "舟": "zhou", "桥": "qiao",
    "岸": "an", "岛": "dao", "森": "sen", "鹿": "lu", "兔": "tu", "狐": "hu",
    "熊": "xiong", "鲸": "jing", "燕": "yan", "蝶": "die", "虎": "hu", "马": "ma",
}

# 常见词防误伤：这些词里即使含有成员名的同音字，也不替换（命中整词则不替换该位置）
_COMMON_FALSE_FRIENDS = (
    # 猫猫 -> 毛毛
    "毛毛雨", "毛毛躁躁", "毛毛虫", "毛毛草", "鸡毛蒜皮",
    # 龙娘 -> 姑娘 / 老娘 / 龙阳 等
    "姑娘", "老娘", "娘子", "娘娘", "龙阳", "龙虾", "龙门", "龙头", "龙舟", "龙井", "乌龙",
    # 大肥鱼 -> 大飞鱼 等常见/近形
    "飞鱼", "飞鱼服",
)


def _pinyin_of(ch_or_text):
    if _HAS_PYPINYIN:
        try:
            out = lazy_pinyin(ch_or_text, style=Style.NORMAL, errors="ignore")
            return "".join(out).lower()
        except Exception:  # noqa: BLE001
            pass
    # 降级：逐字查小表，未知字返回 None 表示不可比
    res = []
    for ch in ch_or_text:
        py = _FALLBACK_PINYIN.get(ch)
        if py is None:
            return None
        res.append(py)
    return "".join(res)


def _pinyin_seq(text):
    """逐字拼音列表；任一字不可比则返回 None。"""
    if _HAS_PYPINYIN:
        try:
            return [p.lower() for p in lazy_pinyin(text, style=Style.NORMAL, errors="ignore")]
        except Exception:  # noqa: BLE001
            pass
    out = []
    for ch in text:
        py = _FALLBACK_PINYIN.get(ch)
        if py is None:
            return None
        out.append(py)
    return out


# ---- 受控近音等价类（默认关闭） ----
def _near_key(py):
    """把一个拼音音节映射到近音规范键：n<->l，zh/z ch/c sh/s，ang/an eng/en ing/in。"""
    if not py:
        return py
    s = py
    if s.startswith("zh"):
        s = "z" + s[2:]
    elif s.startswith("ch"):
        s = "c" + s[2:]
    elif s.startswith("sh"):
        s = "s" + s[2:]
    if s.startswith("n"):
        s = "l" + s[1:]
    for a, b in (("ang", "an"), ("eng", "en"), ("ing", "in")):
        if s.endswith(a):
            s = s[: -len(a)] + b
            break
    return s


def _common_word_at(text, start, length, extra_bad=()):
    """该位置是否落在常见词防误伤范围。

    规则：只有当某个常见词**从 start 开始**且比候选片段更长（候选是更长常见词的词头），
    或者某个常见词**结束于 start+length**且比候选片段更长（候选用作更长常见词的词尾），
    才算命中防误伤。这样：
      - 「毛毛雨」里长度为 2 的「毛毛」会被拦（毛毛雨 从 0 开始且更长）；
      - 「大飞鱼」里长度为 3 的「大飞鱼」不会被内部的「飞鱼」误拦（飞鱼 不是从 0 开始）。
    """
    end = start + length
    # 2026-12-21 审查 L3：基础词表已是 tuple，不再每次调用构造 list。
    for w in _COMMON_FALSE_FRIENDS + tuple(extra_bad):
        wl = len(w)
        if wl <= length:
            continue
        if text.startswith(w, start):
            return True
        if end >= wl and text[end - wl:end] == w and end - wl < start:
            return True
    return False


def _ascii_aliases(members):
    """收集所有 2-5 位 ASCII 字母的成员名/别名，返回 {upper: [(id, displayName)]} 与 aliases 映射。"""
    amap = {}
    for m in members:
        names = [m.get("displayName") or ""] + list(m.get("aliases") or [])
        for n in names:
            n = (n or "").strip()
            if 2 <= len(n) <= 5 and n.isascii() and n.isalpha():
                amap.setdefault(n.upper(), []).append(m.get("id"))
    return amap


def _merge_spaced_ascii(text, ascii_names):
    """把被拆开的 ASCII 字母合并：`G P T` / `g.p.t.` / `g-p-t` -> `GPT`；前后非字母数字。

    2026-12-21 审查 L3：正则预编译 + 最多 4 轮迭代（合并后长度只会变短，不会死循环）。
    """
    if not ascii_names:
        return text
    compiled = []
    for up in ascii_names:
        # 构造匹配：字母间可有 空格 / . / - / 零宽（只允许 1 个分隔符），首尾不能贴字母数字
        parts = r"\s*[.\-]?\s*".join(re.escape(ch) for ch in up)
        compiled.append((up, re.compile(r"(?<![A-Za-z0-9])" + parts + r"(?![A-Za-z0-9])", re.IGNORECASE)))
    for _ in range(4):
        changed = False
        for up, pat in compiled:
            new = pat.sub(up, text)
            if new != text:
                text = new
                changed = True
        if not changed:
            break
    return text


def _spoken_aliases(text, members):
    """极窄口语音译：成员名为 GPT（或含 GPT 别名）时，吉皮提/鸡皮踢 -> GPT。"""
    has_gpt = False
    for m in members:
        names = [m.get("displayName") or ""] + list(m.get("aliases") or [])
        if any(n and n.strip().upper() == "GPT" for n in names):
            has_gpt = True
            break
    if has_gpt:
        text = text.replace("吉皮提", "GPT").replace("鸡皮踢", "GPT").replace("吉皮替", "GPT")
    return text


# GPT 英文缩写在 MOSS-TTS-Nano + SenseVoiceSmall 下的高频 ASR 畸变（整词匹配，避开 ChatGPT/PPT/GPT4o 等）
# 2026-12-21 审查 M4：移出高频技术缩写 APT / IGBT / PPG（避免把正常术语误改写成成员名 GPT）。
_GPT_DISTORTION_TOKENS = (
    "GBT", "GPG", "DPT", "TPT", "CPT", "GTT", "GDT", "GPD", "GP7",
    "GBG", "GBD", "GBJ", "GPJ", "HPT", "KPT", "IGPT",
    "VGPT", "AGPT", "NGPT", "PGPT", "GPPT", "GPTT", "VPT", "VTBT",
)
# 中文音译畸变（仅含 GP 或 G屁 的明确形态，避免误伤「急脾气/解脾气」等常见词）
_GPT_CN_DISTORTIONS = ("GP气", "G屁气", "G脾气")


def _fix_gpt_distortions(text, members):
    """仅当成员称呼里含 GPT 时，把 GPT 高频 ASR 畸变词形纠回 GPT（返回 new_text, changes）。"""
    has_gpt = False
    for m in members:
        names = [m.get("displayName") or ""] + list(m.get("aliases") or [])
        if any(n and n.strip().upper() == "GPT" for n in names):
            has_gpt = True
            break
    if not has_gpt:
        return text, []
    changes = []
    out = text
    for tok in _GPT_DISTORTION_TOKENS:
        pat = re.compile(r"(?<![A-Za-z0-9])" + re.escape(tok) + r"(?![A-Za-z0-9])", re.IGNORECASE)
        new = pat.sub("GPT", out)
        if new != out:
            changes.append({"kind": "gpt_distortion", "from": tok, "to": "GPT"})
            out = new
    for tok in _GPT_CN_DISTORTIONS:
        pat = re.compile(re.escape(tok), re.IGNORECASE)
        new = pat.sub("GPT", out)
        if new != out:
            changes.append({"kind": "gpt_cn_distortion", "from": tok, "to": "GPT"})
            out = new
    return out, changes


def _correct_cn_names(text, members, max_chars, use_near=False):
    """在窗口内按拼音同音把成员名/别名的错字纠回正确写法。

    返回 (new_text, changes)。只替换与成员名等长、拼音完全一致的滑窗片段（编辑距离=同音），
    且不在常见词防误伤范围内；`use_near=True` 时允许受控近音（名字长度>=3 才启用）。
    """
    window = text[:max_chars]
    changes = []
    # 构建候选名（displayName + aliases），按长度降序，避免短名先命中
    cands = []
    for m in members:
        names = [m.get("displayName") or ""] + list(m.get("aliases") or [])
        for n in names:
            n = (n or "").strip()
            if len(n) >= 2 and not (n.isascii()):
                cands.append(n)
    cands = sorted(set(cands), key=lambda x: (-len(x), x))
    if not cands:
        return text, changes

    # 已有正确名字的位置不再动
    occupied = [False] * len(window)
    for n in cands:
        start = 0
        while True:
            idx = window.find(n, start)
            if idx < 0:
                break
            for k in range(idx, idx + len(n)):
                occupied[k] = True
            start = idx + len(n)

    out = list(window)
    for name in cands:
        L = len(name)
        pseq = _pinyin_seq(name)
        if pseq is None:
            continue
        for i in range(0, len(window) - L + 1):
            if any(occupied[i:i + L]):
                continue
            seg = window[i:i + L]
            if seg == name:
                continue
            if seg.isascii() or any(not ('\u4e00' <= ch <= '\u9fff') for ch in seg):
                continue
            seq = _pinyin_seq(seg)
            if seq is None or len(seq) != L:
                continue
            if seq == pseq and not _common_word_at(window, i, L):
                out[i:i + L] = list(name)
                changes.append({"start": i, "length": L, "from": seg, "to": name, "kind": "homophone"})
                for k in range(i, i + L):
                    occupied[k] = True
                continue
            if use_near and L >= 3:
                if [_near_key(p) for p in seq] == [_near_key(p) for p in pseq] and not _common_word_at(window, i, L):
                    out[i:i + L] = list(name)
                    changes.append({"start": i, "length": L, "from": seg, "to": name, "kind": "near"})
                    for k in range(i, i + L):
                        occupied[k] = True
    return "".join(out) + text[len(window):], changes


def normalize_prefix(text, members, max_chars=16, use_near=False):
    """对送入受话人分类器的句首 prefix 做动态纠偏（不改原 text 的展示用途）。

    返回 dict:
      - normalized_prefix: 纠偏后的 prefix（长度仍 <= max_chars，除非 ASCII 合并略变）
      - original_prefix: 原始 prefix
      - changes: 变更列表（便于排障/统计）
      - display_text: 始终为原始 text（提醒调用方不污染展示文本）
    """
    raw = (text or "").strip()
    if not raw or not members:
        return {"normalized_prefix": raw[:max_chars], "original_prefix": raw[:max_chars],
                "changes": [], "display_text": raw}
    prefix = raw[:max_chars]
    changes = []

    # 1) 英文缩写合并（G P T -> GPT）
    ascii_map = _ascii_aliases(members)
    if ascii_map:
        merged = _merge_spaced_ascii(prefix, ascii_map)
        if merged != prefix:
            changes.append({"kind": "ascii_merge", "from": prefix, "to": merged})
            prefix = merged

    # 2) 极窄口语音译
    spoken = _spoken_aliases(prefix, members)
    if spoken != prefix:
        changes.append({"kind": "spoken_alias", "from": prefix, "to": spoken})
        prefix = spoken

    # 2b) GPT 高频 ASR 畸变白名单（GBT/GPG/GP7/GP气 等；避开 ChatGPT/PPT/GPT4o）
    fixed, c_gpt = _fix_gpt_distortions(prefix, members)
    if c_gpt:
        changes.extend(c_gpt)
        prefix = fixed

    # 3) 中文拼音同音/受控近音纠偏
    pref2, c2 = _correct_cn_names(prefix, members, max_chars, use_near=use_near)
    if c2:
        changes.extend(c2)
        prefix = pref2

    return {"normalized_prefix": prefix, "original_prefix": raw[:max_chars],
            "changes": changes, "display_text": raw}


def build_scoring_names(members):
    """从 members 构造给 v11/v12 打分的候选：返回 (id -> [displayName, *aliases], 全部候选)。

    重名（跨不同 id 的 displayName+aliases 有相同 casefold）由调用方按「该称呼不触发」处理。
    """
    id_to_names = {}
    all_names = []
    for m in members:
        mid = str(m.get("id") or "").strip()
        if not mid:
            continue
        names = []
        for n in [m.get("displayName") or ""] + list(m.get("aliases") or []):
            n = (n or "").strip()
            if n and n not in names:
                names.append(n)
        if not names:
            names = [mid]
        id_to_names[mid] = names
        all_names.extend(names)
    return id_to_names, all_names
