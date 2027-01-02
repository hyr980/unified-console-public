#![allow(dead_code)]
//! SHA-256（只为本 crate 的 `text_hash` 用）。
//!
//! ⚠️ 为什么自己写而不是加 `sha2` 依赖：
//!    · 这个 crate 原来只有 `sha1`（别的用途），加 `sha2` 是**给依赖树多拉一棵树**
//!      （digest/block-buffer/crypto-common…），为的只是算 16 个十六进制字符；
//!    · 但 `text_hash` 是**要和旧 Node 库里的值逐位对齐**的字段
//!      （`db.mjs:hashIndexText` = `sha256(text).slice(0,16)`），
//!      算错不会报错，只会让 `/vectors` 的陈旧体检把每一条都报成"陈旧"。
//!    ⇒ 所以实现必须能**用一个独立来源交叉验证**（见测试里那几条已知向量）。
//!
//! ⚠️ 这个实现只做一次性哈希（不留流式接口）：`text_hash` 的输入是内存里的一段字符串，
//!    没有分块喂的需求，做成流式反而多一层容易错的状态机。

/// SHA-256 的 64 个轮常量（FIPS 180-4）
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// SHA-256 初始状态（FIPS 180-4 §5.3.3）
const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// `crypto.createHash('sha256').update(s, 'utf8').digest('hex')`
pub fn sha256_hex(input: &str) -> String {
    let digest = sha256(input.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// `hashIndexText(text)` —— **sha256 的前 16 位十六进制**
///
/// 正本 `lib/db.mjs:265`。为什么只取 16 位（64 bit）：它只用来判
/// 「跟算向量时那版文本是否一致」，不是安全用途，几千条撞车概率可忽略。
///
/// ⚠️ 输入必须是**算向量时用的那段文本**（`indexText(...)` 的输出）。
///    拿别的文本算，体检会把每一条都报成"陈旧" —— 而且不报错。
pub fn hash_index_text(text: &str) -> String {
    sha256_hex(text).chars().take(16).collect()
}

/// 文件的 SHA-256（十六进制全 64 位）。
///
/// 用途：附件登记时记指纹，好判断"同名文件是不是同一份"。
/// 正本＝旧 Node `attachments.mjs` 的 `sha256OfFile`。
///
/// ⚠️ 全 64 位，**不是** `hash_index_text` 那个 16 位前缀 ——
///    附件要用完整指纹比"是不是同一份文件"。
pub fn file_sha256_hex(path: &std::path::Path) -> std::io::Result<String> {
    let data = std::fs::read(path)?;
    let digest = sha256(&data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

pub(super) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = H0;

    // 填充：0x80 + 若干 0x00 + 64 位大端比特长度，总长对齐到 64 字节
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ⚠️ 这三条是**公开已知向量**，不是我从自己的输出抄回去的 ——
    ///    抄自己的输出只能证明"没变"，证明不了"对"。
    ///    `sha256("")` 与 `sha256("abc")` 是 FIPS 180-4 附录里的标准例子。
    #[test]
    fn 空串与abc对上标准向量() {
        assert_eq!(
            sha256_hex(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// 跨多个块（>55 字节会触发第二个块），专门验填充边界
    #[test]
    fn 长文本对上标准向量() {
        // FIPS 180-4：448 位（56 字节）的消息 "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        assert_eq!(
            sha256_hex("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // 正好 64 字节（要补一整块）
        let m = "a".repeat(64);
        assert_eq!(
            sha256_hex(&m),
            // 独立算过：printf 'a%.0s' {1..64} | sha256sum
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        );
    }

    #[test]
    fn 索引指纹只取前十六位() {
        let h = hash_index_text("abc");
        assert_eq!(h.len(), 16, "text_hash 必须只有 16 个字符");
        assert_eq!(h, "ba7816bf8f01cfea");
        // 空输入也得给值（正本 `String(text ?? '')`）
        assert_eq!(hash_index_text("").len(), 16);
    }

    #[test]
    fn 不同文本指纹不同() {
        // 判据要能区分正反：改一个字必须变
        assert_ne!(
            hash_index_text("标题\n正文"),
            hash_index_text("标题\n正文 ")
        );
        assert_ne!(hash_index_text("a"), hash_index_text("A"));
    }
}
