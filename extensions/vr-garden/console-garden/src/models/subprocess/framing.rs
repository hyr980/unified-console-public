//! 帧格式：一行 JSON 头部，紧跟头部声明长度的原始字节。
//!
//! 为什么不用纯 JSON Lines：合成结果是音频、转写输入是 WAV，都是二进制。
//! 纯文本行要么得引入 base64（要么自己手搓），要么得十六进制编码翻倍。
//! 头部 + 原始载荷既不用编码、也不用新增依赖，而且一行头部仍然能直接看：
//!
//! ```text
//! {"jobId":"j1","op":"transcribe","payloadBytes":160044}\n
//! <160044 字节原始 WAV>
//! ```
//!
//! 载荷长度由 `write_frame` 按实际字节数填写，调用方不用自己数，少一类对不上的 bug。
//! 一旦子进程谎报长度，错位会被下一帧的头部解析当场抓成协议违规，不会悄悄喂脏数据。

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::channel::{Frame, snippet};

/// 头部一行的字节上限。超了判协议违规，不让一个失控的子进程把内存吃满。
pub const MAX_HEADER_BYTES: usize = 4 * 1024 * 1024;

/// 单帧载荷的字节上限。一段录音、一段合成音频都远到不了这个量级。
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

/// 头部里声明载荷长度的字段名。
pub const PAYLOAD_LEN_FIELD: &str = "payloadBytes";

/// 帧层面的错误。全部都是致命的：出现一个就说明这条通道不能再用了。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    /// 对面正常关闭，后面没有帧了。
    Eof,
    /// 读写管道本身出错。
    Io(String),
    /// 头部一行太长还没换行。
    HeaderTooLong { limit: usize },
    /// 头部不是合法 JSON。
    HeaderNotJson { detail: String },
    /// 头部不是 JSON 对象。
    HeaderNotObject,
    /// 头部读到流末尾都没有换行。
    HeaderTruncated,
    /// `payloadBytes` 不是非负整数。
    PayloadFieldInvalid { detail: String },
    /// 声明的载荷超过上限。
    PayloadTooLarge { declared: u64, limit: usize },
    /// 声明了这么多字节，实际不够就断流了。
    PayloadTruncated { declared: u64 },
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Eof => write!(f, "对端已关闭，没有更多帧"),
            Self::Io(detail) => write!(f, "管道读写失败：{detail}"),
            Self::HeaderTooLong { limit } => {
                write!(f, "头部超过 {limit} 字节还没换行，判协议违规")
            }
            Self::HeaderNotJson { detail } => write!(f, "头部不是合法 JSON：{detail}"),
            Self::HeaderNotObject => write!(f, "头部不是 JSON 对象"),
            Self::HeaderTruncated => write!(f, "头部读到流末尾都没有换行，判协议违规"),
            Self::PayloadFieldInvalid { detail } => write!(f, "{PAYLOAD_LEN_FIELD} 无效：{detail}"),
            Self::PayloadTooLarge { declared, limit } => {
                write!(f, "载荷声明 {declared} 字节，超过上限 {limit}")
            }
            Self::PayloadTruncated { declared } => {
                write!(f, "载荷声明 {declared} 字节，实际提前断流")
            }
        }
    }
}

impl std::error::Error for FrameError {}

/// 写一帧。载荷长度由本函数按 `payload.len()` 填入头部。
pub async fn write_frame<W>(
    writer: &mut W,
    header: &Value,
    payload: &[u8],
) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin,
{
    let mut header = header.clone();
    let Value::Object(map) = &mut header else {
        return Err(FrameError::HeaderNotObject);
    };
    map.insert(PAYLOAD_LEN_FIELD.to_string(), Value::from(payload.len()));

    let mut line = serde_json::to_string(&header)
        .map_err(|e| FrameError::Io(format!("头部序列化失败：{e}")))?;
    // serde_json 的紧凑输出不含裸换行，这里的换行是唯一的帧分隔符。
    line.push('\n');

    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|e| FrameError::Io(e.to_string()))?;
    if !payload.is_empty() {
        writer
            .write_all(payload)
            .await
            .map_err(|e| FrameError::Io(e.to_string()))?;
    }
    writer
        .flush()
        .await
        .map_err(|e| FrameError::Io(e.to_string()))
}

/// 读一帧。
pub async fn read_frame<R>(reader: &mut R) -> Result<Frame, FrameError>
where
    R: AsyncBufRead + Unpin,
{
    let line = read_line_capped(reader, MAX_HEADER_BYTES).await?;

    let header: Value = serde_json::from_slice(&line).map_err(|e| FrameError::HeaderNotJson {
        detail: format!("{e}：{}", snippet(&String::from_utf8_lossy(&line))),
    })?;
    if !header.is_object() {
        return Err(FrameError::HeaderNotObject);
    }

    let declared = match header.get(PAYLOAD_LEN_FIELD) {
        None | Some(Value::Null) => 0,
        Some(value) => value
            .as_u64()
            .ok_or_else(|| FrameError::PayloadFieldInvalid {
                detail: format!("应为非负整数，实为 {value}"),
            })?,
    };
    if declared > MAX_PAYLOAD_BYTES as u64 {
        return Err(FrameError::PayloadTooLarge {
            declared,
            limit: MAX_PAYLOAD_BYTES,
        });
    }

    let mut payload = vec![0u8; declared as usize];
    if declared > 0 {
        reader
            .read_exact(&mut payload)
            .await
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::UnexpectedEof => FrameError::PayloadTruncated { declared },
                _ => FrameError::Io(e.to_string()),
            })?;
    }

    Ok(Frame { header, payload })
}

/// 按上限读一行（不含换行符）。
///
/// 不用 `AsyncBufReadExt::lines`：它没有长度上限，对面不发换行就能把内存读爆。
/// 这里用 `fill_buf` / `consume` 边读边数，超了立刻返回。
async fn read_line_capped<R>(reader: &mut R, limit: usize) -> Result<Vec<u8>, FrameError>
where
    R: AsyncBufRead + Unpin,
{
    let mut out: Vec<u8> = Vec::new();
    loop {
        let mut consumed = 0usize;
        let mut found_newline = false;
        let mut at_eof = false;

        {
            let available = reader
                .fill_buf()
                .await
                .map_err(|e| FrameError::Io(e.to_string()))?;
            if available.is_empty() {
                at_eof = true;
            } else if let Some(idx) = available.iter().position(|&b| b == b'\n') {
                out.extend_from_slice(&available[..idx]);
                consumed = idx + 1;
                found_newline = true;
            } else {
                let len = available.len();
                out.extend_from_slice(available);
                consumed = len;
            }
        }

        if consumed > 0 {
            reader.consume(consumed);
        }
        if out.len() > limit {
            return Err(FrameError::HeaderTooLong { limit });
        }
        if found_newline {
            return Ok(out);
        }
        if at_eof {
            return Err(if out.is_empty() {
                FrameError::Eof
            } else {
                FrameError::HeaderTruncated
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::BufReader;

    /// 把字节写进一端，另一端用 BufReader 读。
    async fn read_from_bytes(bytes: Vec<u8>) -> Result<Frame, FrameError> {
        let (mut tx, rx) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move {
            let _ = tx.write_all(&bytes).await;
        });
        let mut reader = BufReader::new(rx);
        read_frame(&mut reader).await
    }

    #[tokio::test]
    async fn roundtrip_carries_header_and_payload() {
        let (mut tx, rx) = tokio::io::duplex(64 * 1024);
        let payload = vec![0u8, 1, 2, 0xff];
        let header = json!({"jobId": "j1", "ok": true});
        let writer = tokio::spawn(async move {
            let res = write_frame(&mut tx, &header, &payload).await;
            res.is_ok()
        });

        let mut reader = BufReader::new(rx);
        let frame = read_frame(&mut reader).await.expect("应读到一帧");
        assert!(writer.await.expect("写任务不该 panic"), "写帧该成功");
        assert_eq!(frame.header["jobId"], json!("j1"));
        assert_eq!(frame.header["ok"], json!(true));
        assert_eq!(
            frame.header[PAYLOAD_LEN_FIELD],
            json!(4),
            "载荷长度该由 write_frame 自动填"
        );
        assert_eq!(frame.payload, vec![0u8, 1, 2, 0xff]);
    }

    #[tokio::test]
    async fn empty_payload_is_a_valid_frame() {
        let (mut tx, rx) = tokio::io::duplex(1024);
        let header = json!({"jobId": "j2"});
        tokio::spawn(async move {
            let _ = write_frame(&mut tx, &header, &[]).await;
        });
        let mut reader = BufReader::new(rx);
        let frame = read_frame(&mut reader).await.expect("空载荷也是合法帧");
        assert!(frame.payload.is_empty());
    }

    #[tokio::test]
    async fn eof_without_data_is_eof_not_error() {
        let got = read_from_bytes(Vec::new()).await;
        assert_eq!(got, Err(FrameError::Eof));
    }

    #[tokio::test]
    async fn non_json_header_is_reported_as_protocol_error() {
        // 子进程把日志打到 stdout 就长这样
        let got = read_from_bytes(b"Traceback (most recent call last):\n".to_vec()).await;
        assert!(
            matches!(got, Err(FrameError::HeaderNotJson { .. })),
            "非 JSON 头部要单列，实得 {got:?}"
        );
    }

    #[tokio::test]
    async fn truncated_payload_is_reported() {
        let mut bytes = br#"{"jobId":"j1","payloadBytes":16}"#.to_vec();
        bytes.push(b'\n');
        bytes.extend_from_slice(&[1, 2, 3]);
        let got = read_from_bytes(bytes).await;
        assert_eq!(got, Err(FrameError::PayloadTruncated { declared: 16 }));
    }

    #[tokio::test]
    async fn oversized_payload_is_rejected_before_allocating() {
        let mut bytes = format!(
            "{{\"jobId\":\"j1\",\"{PAYLOAD_LEN_FIELD}\":{}}}",
            MAX_PAYLOAD_BYTES as u64 + 1
        )
        .into_bytes();
        bytes.push(b'\n');
        let got = read_from_bytes(bytes).await;
        assert!(matches!(got, Err(FrameError::PayloadTooLarge { .. })));
    }

    #[tokio::test]
    async fn header_over_the_cap_is_stopped_at_the_cap() {
        // 直接喂给 `read_line_capped` 一个小上限，验证「超了就停」这条逻辑本身，
        // 不用真写 4 MB。上限是由 `read_frame` 传进去的那个常量。
        let (mut tx, rx) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let chunk = vec![b'a'; 256];
            for _ in 0..8 {
                if tx.write_all(&chunk).await.is_err() {
                    return;
                }
            }
        });
        let mut reader = BufReader::new(rx);
        let got = read_line_capped(&mut reader, 32).await;
        assert_eq!(
            got,
            Err(FrameError::HeaderTooLong { limit: 32 }),
            "超限要被截停，而不是一直攒"
        );
    }

    #[tokio::test]
    async fn unterminated_header_at_eof_is_not_mistaken_for_a_frame() {
        // 断流前没等到换行：这是截断，不是「没有更多帧」。
        let got = read_from_bytes(br#"{"jobId":"j1""#.to_vec()).await;
        assert_eq!(got, Err(FrameError::HeaderTruncated));
    }
}
