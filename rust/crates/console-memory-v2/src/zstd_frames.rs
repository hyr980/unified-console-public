//! Bounded decoder for RFC 8878 concatenated zstd frames, as used by DSH session.v4.jsonl.zstd.
//! Frame boundaries are derived from headers and block lengths, never by searching for magic bytes.

use std::io::Read;

use crate::{MemoryError, Result};

pub const ZSTD_MAGIC: u32 = 0xFD2F_B528;

#[derive(Debug, Clone, Copy)]
pub struct DecodeLimits {
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_frames: usize,
    pub max_window_log: u32,
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self {
            max_input_bytes: 32 * 1024 * 1024,
            max_output_bytes: 32 * 1024 * 1024,
            max_frames: 100_000,
            max_window_log: 27,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFrames {
    /// Concatenated contents of complete frames only.
    pub data: Vec<u8>,
    pub frame_count: usize,
    pub skippable_frame_count: usize,
    /// Offset immediately after the last complete frame.
    pub complete_input_offset: usize,
    /// Bytes in an incomplete trailing frame; retry after the writer appends more data.
    pub trailing_bytes: usize,
}

fn invalid(pos: usize, msg: impl std::fmt::Display) -> MemoryError {
    MemoryError::InvalidArgument(format!("zstd frame at byte {pos}: {msg}"))
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let out = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(out)
    }
}

enum Frame {
    Complete {
        end: usize,
        skippable: bool,
        content_size: Option<u64>,
        dictionary: u32,
        window: u64,
    },
    Incomplete,
}

fn le(bytes: &[u8]) -> u64 {
    let mut n = 0u64;
    for (i, b) in bytes.iter().enumerate() {
        n |= u64::from(*b) << (8 * i);
    }
    n
}

macro_rules! need {
    ($c:expr, $n:expr) => {
        match $c.take($n) {
            Some(v) => v,
            None => return Ok(Frame::Incomplete),
        }
    };
}

fn next_frame(buf: &[u8], start: usize) -> Result<Frame> {
    let rest = &buf[start..];
    if rest.len() < 4 {
        let standard = ZSTD_MAGIC.to_le_bytes();
        let skip = [0x50, 0x2a, 0x4d, 0x18];
        let maybe_skip = (rest[0] & 0xf0) == 0x50 && rest[1..] == skip[1..rest.len()];
        if standard.starts_with(rest) || maybe_skip {
            return Ok(Frame::Incomplete);
        }
        return Err(invalid(start, "invalid magic"));
    }
    let mut c = Cursor { buf, pos: start };
    let magic = le(need!(c, 4)) as u32;
    if (0x184D_2A50..=0x184D_2A5F).contains(&magic) {
        let size = le(need!(c, 4));
        let size = usize::try_from(size).map_err(|_| invalid(start, "skippable size overflow"))?;
        need!(c, size);
        return Ok(Frame::Complete {
            end: c.pos,
            skippable: true,
            content_size: None,
            dictionary: 0,
            window: 0,
        });
    }
    if magic != ZSTD_MAGIC {
        return Err(invalid(start, "invalid magic"));
    }
    let fhd = need!(c, 1)[0];
    if fhd & 0x08 != 0 {
        return Err(invalid(start, "reserved frame header bit"));
    }
    let single = fhd & 0x20 != 0;
    let checksum = fhd & 0x04 != 0;
    let dict_len = [0usize, 1, 2, 4][(fhd & 3) as usize];
    let mut window = 0u64;
    if !single {
        let wd = need!(c, 1)[0];
        let base = 1u64 << (10 + u32::from(wd >> 3));
        window = base + (base / 8) * u64::from(wd & 7);
    }
    let dictionary = le(need!(c, dict_len)) as u32;
    let fcs_len = match fhd >> 6 {
        0 => usize::from(single),
        1 => 2,
        2 => 4,
        _ => 8,
    };
    let content_size = if fcs_len == 0 {
        None
    } else {
        let n = le(need!(c, fcs_len));
        Some(if fcs_len == 2 { n + 256 } else { n })
    };
    if single {
        window = content_size.unwrap_or(0);
    }
    loop {
        let h = le(need!(c, 3)) as u32;
        let last = h & 1 != 0;
        let kind = (h >> 1) & 3;
        let size = (h >> 3) as usize;
        if kind == 3 {
            return Err(invalid(start, "reserved block type"));
        }
        let max_block = usize::try_from(window.min(128 * 1024)).unwrap_or(128 * 1024);
        if size > max_block {
            return Err(invalid(start, "block exceeds maximum block size"));
        }
        need!(c, if kind == 1 { 1 } else { size });
        if last {
            break;
        }
    }
    if checksum {
        need!(c, 4);
    }
    Ok(Frame::Complete {
        end: c.pos,
        skippable: false,
        content_size,
        dictionary,
        window,
    })
}

/// Decode all complete frames. An incomplete tail is deferred; malformed complete data is an error.
/// No dictionary support: frames declaring a dictionary are rejected.
pub fn decode_zstd_frames(input: &[u8], limits: &DecodeLimits) -> Result<DecodedFrames> {
    if input.len() > limits.max_input_bytes {
        return Err(invalid(0, "input exceeds size limit"));
    }
    if !(10..=31).contains(&limits.max_window_log) {
        return Err(invalid(0, "max_window_log must be between 10 and 31"));
    }
    let mut out = DecodedFrames {
        data: Vec::new(),
        frame_count: 0,
        skippable_frame_count: 0,
        complete_input_offset: 0,
        trailing_bytes: 0,
    };
    let mut pos = 0;
    while pos < input.len() {
        let (end, skippable, content_size, dictionary, window) = match next_frame(input, pos)? {
            Frame::Incomplete => {
                out.trailing_bytes = input.len() - pos;
                break;
            }
            Frame::Complete {
                end,
                skippable,
                content_size,
                dictionary,
                window,
            } => (end, skippable, content_size, dictionary, window),
        };
        if out.frame_count + out.skippable_frame_count >= limits.max_frames {
            return Err(invalid(pos, "frame count exceeds limit"));
        }
        if skippable {
            out.skippable_frame_count += 1;
            pos = end;
            out.complete_input_offset = end;
            continue;
        }
        if dictionary != 0 {
            return Err(invalid(
                pos,
                format!("unsupported dictionary id {dictionary}"),
            ));
        }
        if window > (1u64 << limits.max_window_log) {
            return Err(invalid(pos, "window exceeds limit"));
        }
        let remaining = limits.max_output_bytes.saturating_sub(out.data.len());
        if content_size.map(|n| n > remaining as u64).unwrap_or(false) {
            return Err(invalid(pos, "decoded output exceeds size limit"));
        }
        let mut reader = &input[pos..end];
        let mut decoder = zstd::stream::read::Decoder::with_buffer(&mut reader)
            .map_err(|e| invalid(pos, e))?
            .single_frame();
        decoder
            .window_log_max(limits.max_window_log)
            .map_err(|e| invalid(pos, e))?;
        let before = out.data.len();
        let mut chunk = vec![0u8; 16 * 1024];
        loop {
            let remaining = limits.max_output_bytes - out.data.len();
            // Read one extra byte at most to distinguish an exact fit from overflow.
            let want = if remaining >= chunk.len() {
                chunk.len()
            } else {
                remaining + 1
            };
            match decoder.read(&mut chunk[..want]) {
                Ok(0) => break,
                Ok(n) => {
                    if n > remaining {
                        return Err(invalid(pos, "decoded output exceeds size limit"));
                    }
                    out.data.extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(invalid(pos, e)),
            }
        }
        decoder.finish_frame().map_err(|e| invalid(pos, e))?;
        drop(decoder);
        if !reader.is_empty() {
            return Err(invalid(pos, "decoder did not consume the complete frame"));
        }
        if let Some(expected) = content_size {
            if expected != (out.data.len() - before) as u64 {
                return Err(invalid(pos, "decoded content size mismatch"));
            }
        }
        out.frame_count += 1;
        pos = end;
        out.complete_input_offset = end;
    }
    Ok(out)
}
