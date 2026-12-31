"""stdin/stdout 帧协议（与 console-garden 的 src/models/subprocess/framing.rs 对齐）。

一帧 = 一行 UTF-8 JSON 头部 + 紧跟其后的 `payloadBytes` 字节原始载荷。
stdout 只走协议帧；任何日志、告警、Traceback 一律写 stderr，
否则 Rust 侧会把日志行当成非法头部并判定协议违规、杀掉通道。
"""

import json
import sys

MAX_HEADER_BYTES = 4 * 1024 * 1024
MAX_PAYLOAD_BYTES = 64 * 1024 * 1024


def read_frame(reader, max_header_bytes=MAX_HEADER_BYTES):
    """从二进制输入流读一帧。返回 (header: dict, payload: bytes)；EOF 返回 (None, b"")。"""
    line = reader.readline(max_header_bytes + 1)
    if not line:
        return None, b""
    if len(line) > max_header_bytes and not (
        len(line) == max_header_bytes + 1 and line.endswith(b"\n")
    ):
        raise ValueError(f"帧头部超过上限 {max_header_bytes} 字节")
    if not line.endswith(b"\n"):
        raise ValueError("帧头部读到流末尾都没有换行")
    try:
        header = json.loads(line.decode("utf-8"))
    except Exception as e:  # 非法头部 = 通道已错位，直接抛出让主循环退出
        raise ValueError(f"帧头部不是合法 JSON：{e}；原文={line[:200]!r}")
    if not isinstance(header, dict):
        raise ValueError("帧头部不是 JSON 对象")
    declared = header.get("payloadBytes") or 0
    if not isinstance(declared, int) or declared < 0:
        raise ValueError(f"payloadBytes 非法：{declared!r}")
    if declared > MAX_PAYLOAD_BYTES:
        raise ValueError(f"载荷声明 {declared} 超过上限 {MAX_PAYLOAD_BYTES}")
    payload = b""
    if declared > 0:
        payload = reader.read(declared)
        if len(payload) != declared:
            raise ValueError(f"载荷声明 {declared} 字节，实际只读到 {len(payload)}")
    return header, payload


def write_frame(stream, header, payload=b""):
    """写一帧：头部（自动填 payloadBytes）+ 原始载荷，立刻 flush。"""
    h = dict(header)
    h["payloadBytes"] = len(payload)
    line = json.dumps(h, ensure_ascii=False, separators=(",", ":")).encode("utf-8") + b"\n"
    stream.write(line)
    if payload:
        stream.write(payload)
    stream.flush()


def log(msg):
    """诊断日志写 stderr（Rust 侧会把它收进 stderr 尾巴用于报错诊断）。"""
    try:
        sys.stderr.write("[worker] " + str(msg) + "\n")
        sys.stderr.flush()
    except Exception:
        pass
