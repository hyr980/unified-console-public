//! Monotonic ULID generation and validation for Office v2 identifiers.

use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore;

pub const LOBBY_WORKSPACE_ID: &str = "ws_lobby";
pub const LOBBY_ROOM_ID: &str = "room_lobby";

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const ULID_LEN: usize = 26;
const TS_MASK: u64 = 0xFFFF_FFFF_FFFF; // 48 bits
const RAND_MASK: u128 = 0xFFFF_FFFF_FFFF_FFFF_FFFF; // 80 bits

static STATE: OnceLock<Mutex<(u64, u128)>> = OnceLock::new();

fn state() -> &'static Mutex<(u64, u128)> {
    STATE.get_or_init(|| Mutex::new((0, 0)))
}

fn current_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
        & TS_MASK
}

fn random_u80() -> u128 {
    let mut bytes = [0u8; 10];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut val = 0u128;
    for b in bytes {
        val = (val << 8) | u128::from(b);
    }
    val
}

fn encode_ulid(ts_ms: u64, rand_bits: u128) -> String {
    let mut out = [0u8; ULID_LEN];
    let ts = ts_ms & TS_MASK;
    for i in 0..10 {
        let shift = (9 - i) * 5;
        let idx = ((ts >> shift) & 0x1F) as usize;
        out[i] = ALPHABET[idx];
    }
    let r = rand_bits & RAND_MASK;
    for i in 0..16 {
        let shift = (15 - i) * 5;
        let idx = ((r >> shift) & 0x1F) as usize;
        out[10 + i] = ALPHABET[idx];
    }
    // SAFETY: every byte comes from ASCII ALPHABET.
    String::from_utf8(out.to_vec()).expect("ULID alphabet is valid UTF-8")
}

fn is_crockford_base32_upper(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'A'..=b'H' | b'J' | b'K' | b'M' | b'N' | b'P'..=b'T' | b'V'..=b'Z')
}

/// Generates a 26-char Crockford Base32 monotonic ULID (48-bit ms timestamp + 80-bit random/incremented randomness).
/// Monotonically strictly increasing even when called multiple times within the same millisecond.
pub fn new_ulid() -> String {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let now_ms = current_timestamp_ms();
    if now_ms > guard.0 {
        guard.0 = now_ms;
        guard.1 = random_u80();
    } else if guard.1 < RAND_MASK {
        guard.1 += 1;
    } else {
        // 80-bit randomness overflow within the same millisecond: advance ms and re-seed.
        guard.0 = guard.0.wrapping_add(1) & TS_MASK;
        guard.1 = random_u80();
    }
    encode_ulid(guard.0, guard.1)
}

/// Generates `ws_<26-char ULID>`.
pub fn new_workspace_id() -> String {
    format!("ws_{}", new_ulid())
}

/// Generates `room_<26-char ULID>`.
pub fn new_room_id() -> String {
    format!("room_{}", new_ulid())
}

/// Generates `msg_<26-char ULID>`.
pub fn new_msg_id() -> String {
    format!("msg_{}", new_ulid())
}

/// Validates a bare 26-char uppercase Crockford Base32 ULID (`0-9A-HJKMNP-TV-Z`),
/// with the first character restricted to `0-7` so the decoded value fits in 128 bits.
pub fn is_valid_ulid(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == ULID_LEN
        && matches!(bytes[0], b'0'..=b'7')
        && bytes[1..].iter().all(|&b| is_crockford_base32_upper(b))
}

/// Validates `<prefix>_<26 Crockford Base32 chars>` (uppercase `0-9A-HJKMNP-TV-Z`).
/// Special cases allowed:
/// - `prefix == "room"` and `id == "room_lobby"` -> `true`
/// - `prefix == "ws"` and `id == "ws_lobby"` -> `true`
/// Rejects lowercase, `I`/`L`/`O`/`U`, wrong prefix, wrong length, extra chars.
pub fn is_valid_prefixed_ulid(prefix: &str, id: &str) -> bool {
    if prefix == "room" && id == LOBBY_ROOM_ID {
        return true;
    }
    if prefix == "ws" && id == LOBBY_WORKSPACE_ID {
        return true;
    }
    match id.strip_prefix(prefix).and_then(|rest| rest.strip_prefix('_')) {
        Some(ulid) => is_valid_ulid(ulid),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulid_length_and_alphabet() {
        let id = new_ulid();
        assert_eq!(id.len(), 26);
        assert!(is_valid_ulid(&id));
        assert!(id.bytes().all(is_crockford_base32_upper));
    }

    #[test]
    fn encode_ulid_boundary_values() {
        assert_eq!(encode_ulid(0, 0), "00000000000000000000000000");
        assert_eq!(
            encode_ulid(TS_MASK, RAND_MASK),
            "7ZZZZZZZZZZZZZZZZZZZZZZZZZ"
        );
    }

    #[test]
    fn monotonic_strictly_increasing_in_burst() {
        let mut prev = new_ulid();
        for _ in 0..1000 {
            let cur = new_ulid();
            assert!(
                prev < cur,
                "expected strict monotonicity: prev={prev} cur={cur}"
            );
            prev = cur;
        }
    }

    #[test]
    fn prefixed_helpers_format_and_validate() {
        let ws = new_workspace_id();
        assert!(ws.starts_with("ws_"));
        assert_eq!(ws.len(), 3 + 26);
        assert!(is_valid_prefixed_ulid("ws", &ws));

        let room = new_room_id();
        assert!(room.starts_with("room_"));
        assert_eq!(room.len(), 5 + 26);
        assert!(is_valid_prefixed_ulid("room", &room));

        let msg = new_msg_id();
        assert!(msg.starts_with("msg_"));
        assert_eq!(msg.len(), 4 + 26);
        assert!(is_valid_prefixed_ulid("msg", &msg));
    }

    #[test]
    fn is_valid_prefixed_ulid_accepts_and_rejects() {
        let valid_bare = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        assert!(is_valid_ulid(valid_bare));
        assert!(is_valid_prefixed_ulid("room", &format!("room_{valid_bare}")));
        assert!(is_valid_prefixed_ulid("ws", &format!("ws_{valid_bare}")));
        assert!(is_valid_prefixed_ulid("msg", &format!("msg_{valid_bare}")));

        // Special lobby constants
        assert!(is_valid_prefixed_ulid("room", LOBBY_ROOM_ID));
        assert!(is_valid_prefixed_ulid("ws", LOBBY_WORKSPACE_ID));

        // Wrong prefix (including lobby IDs)
        assert!(!is_valid_prefixed_ulid("msg", LOBBY_ROOM_ID));
        assert!(!is_valid_prefixed_ulid("ws", LOBBY_ROOM_ID));
        assert!(!is_valid_prefixed_ulid("room", LOBBY_WORKSPACE_ID));
        assert!(!is_valid_prefixed_ulid("msg", &format!("room_{valid_bare}")));

        // Excluded Crockford chars: I, L, O, U
        for bad in ['I', 'L', 'O', 'U'] {
            let mut s = valid_bare.to_string();
            s.replace_range(25..26, &bad.to_string());
            assert!(!is_valid_ulid(&s), "should reject {bad}");
            assert!(
                !is_valid_prefixed_ulid("msg", &format!("msg_{s}")),
                "should reject prefixed {bad}"
            );
        }

        // Lowercase
        let lower = valid_bare.to_ascii_lowercase();
        assert!(!is_valid_ulid(&lower));
        assert!(!is_valid_prefixed_ulid("msg", &format!("msg_{lower}")));

        // Wrong length / extra chars
        assert!(!is_valid_ulid(&valid_bare[..25]));
        assert!(!is_valid_ulid(&format!("{valid_bare}0")));
        assert!(!is_valid_prefixed_ulid("msg", &format!("msg_{}", &valid_bare[..25])));
        assert!(!is_valid_prefixed_ulid("msg", &format!("msg_{valid_bare}0")));
        assert!(!is_valid_prefixed_ulid("msg", &format!("msg_{valid_bare}_")));
        assert!(!is_valid_prefixed_ulid("msg", valid_bare));
    }

    #[test]
    fn first_char_128bit_overflow_boundary() {
        let max_valid = "7ZZZZZZZZZZZZZZZZZZZZZZZZZ";
        assert!(is_valid_ulid(max_valid));
        assert!(is_valid_prefixed_ulid("msg", &format!("msg_{max_valid}")));
        assert!(is_valid_prefixed_ulid("room", &format!("room_{max_valid}")));
        assert!(is_valid_prefixed_ulid("ws", &format!("ws_{max_valid}")));

        for first in ['8', '9', 'Z'] {
            let overflow = format!("{first}0000000000000000000000000");
            assert!(!is_valid_ulid(&overflow), "should reject leading {first}");
            assert!(
                !is_valid_prefixed_ulid("msg", &format!("msg_{overflow}")),
                "should reject prefixed leading {first}"
            );
        }
    }
}
