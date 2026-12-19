//! `/multi` —— 多维度检索：一次返回 related / diverse / recent / 同类 四组。
//!
//! 正本＝旧 Node `index.mjs:1998`（路由）+ `lib/multi.mjs`（组装）
//!        + `lib/hybrid.mjs`（BM25 / RRF / MMR）+ `lib/factindex.mjs`（事实索引）
//!        + `lib/recall.mjs`（向量路与 superseded 降权）。
//!
//! ⚠️⚠️ 为什么这块不能"简化成一条 SQL 排序"：
//!    四组回答的是**四个不同问题**，而且它们的分数来自三种不同量纲的东西
//!    （余弦 0~1、BM25 0~250、RRF ~0.03）。正本为此定了几条硬规矩，逐条抄在这里：
//!
//!    ① **竞争档（origin='pool'）不进任何检索路**。池子 2462 条占全库 83%，
//!       实测搜技术问题 top-8 全是池子，静态层真答案一条进不来。
//!       向量、BM25、facts 三条路各掐一次 —— 少掐一条那个口子就漏。
//!    ② **superseded 降权不剔除**：按名次分区挪到最后，不乘系数
//!       （三种量纲下没有哪个固定倍数能"刚好压到后面一点"）。
//!    ③ **事实式查询跳过向量路**：实测 仅 BM25 @5 74.1% / 仅向量 @5 19.7% /
//!       两者 RRF @5 61.8% —— 融合反而比单 BM25 还差，因为向量只编码
//!       「标题＋首段160字＋关键词」，正文事实根本没进去。
//!    ④ **域过滤下推到召回层**，不是召回完再砍：交接库有 102 条带向量，
//!       事后砍会让它们白占候选名额，把本域该回来的挤出去。
//!
//! ⚠️ 本文件**不依赖 ONNX**：`search_vector` 拿不到编码能力时返回空，
//!    由融合层自动退化成纯 BM25（正本 `searchVector` 的 try/catch 同理）。
//!    降级要**说出来**，不能假装"向量搜过了、就这些结果"。

use crate::jscompat::js_number;
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// MiniSearch 的 BM25 参数（`minisearch@7.2.0` 的 `defaultBM25params`）
const BM25_K: f64 = 1.2;
const BM25_B: f64 = 0.7;
const BM25_D: f64 = 0.5;

/// BM25 三路的字段权重（正本 `hybrid.mjs` 的 `searchOptions.boost`）
const BOOST_TITLE: f64 = 1.5;
const BOOST_ALIASES: f64 = 1.0;
const BOOST_SECTIONS: f64 = 1.2;

/// 事实路权重（正本 `hybrid.mjs:searchBM25` 的 `W = 50`）
///
/// ⚠️ 这个 50 不是拍脑袋：实测 权重 1 → @5 57.5%，5 → 71.1%，20 → 73.5%，
///    50 → 74.1%；选 50 而不是"只走 facts"是为了保住那 0.4%
///    只有概念路找得到的（标题里有、正文里反而没有的短标识）。
const FACTS_W: f64 = 50.0;

/// RRF 的 k（正本 `hybrid.mjs:rrf` 的默认 60，论文推荐值）
const RRF_K: f64 = 60.0;

// ───────────────────────── 分词（两套，别混） ─────────────────────────

/// `hybrid.mjs:tokenize` —— **BM25 用**
///
/// 英文/数字按词（≥2 个字符），中文按 2-gram，单字中文单独进。
/// ⚠️ 与 `factindex.mjs:tokenize` **完全相同**（正本注释："与 hybrid.mjs 保持同一口径，别各写一套"），
///    所以这里只有一份实现，两个索引共用。
fn tokenize(text: &str) -> Vec<String> {
    let s = text.to_lowercase();
    let mut out: Vec<String> = Vec::new();
    // `/[a-z0-9_]+/g` 且长度 ≥2
    let mut cur = String::new();
    for ch in s.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            cur.push(ch);
        } else {
            if cur.chars().count() >= 2 {
                out.push(cur.clone());
            }
            cur.clear();
        }
    }
    if cur.chars().count() >= 2 {
        out.push(cur);
    }
    // 中文：`/[^\u4e00-\u9fa5]/g` 剔掉后按 bigram
    let zh: String = s
        .chars()
        .filter(|c| ('\u{4e00}'..='\u{9fa5}').contains(c))
        .collect();
    let zc: Vec<char> = zh.chars().collect();
    for i in 0..zc.len().saturating_sub(1) {
        out.push(zc[i..i + 2].iter().collect());
    }
    if zc.len() == 1 {
        out.push(zc[0].to_string());
    }
    out
}

// ───────────────────────── BM25 索引 ─────────────────────────

/// 一条可检索文档（概念索引：title / aliases / sections）
#[derive(Clone)]
struct Doc {
    id: i64,
    domain: String,
    /// 每个字段的去重词数（MiniSearch 的 `fieldLength` 用的是 `new Set(tokens).size`）
    ///
    /// ⚠️ 不存 token 列表本身：BM25 只需要词频（已进 `index`）和**长度**，
    ///    把整份 token 留住等于把全库正文换个形式又存了一遍。
    lens: [f64; 3],
}

/// 文档字段数（MiniSearch 的 `fieldLength` 是**每个字段一个长度**，不是一个总长）
const NFIELDS: usize = 3;

/// 词 → (字段号 → {文档 id → 词频})
type TermIndex = HashMap<String, HashMap<usize, HashMap<i64, f64>>>;

struct Bm25 {
    docs: Vec<Doc>,
    index: TermIndex,
    /// 每个字段的平均长度（MiniSearch 的 `_avgFieldLength`）
    avg_len: [f64; NFIELDS],
    /// 每个字段的"匹配文档数"基线：MiniSearch 传的是 `fieldTermFreqs.size`，
    /// 也就是**这个字段里有该词的文档数**
    n_docs: f64,
}

impl Bm25 {
    fn build(rows: Vec<(i64, String, String, String, String, String)>) -> Self {
        // rows: (id, title, aliases_json, body, category, domain)
        let mut docs = Vec::with_capacity(rows.len());
        let mut index: TermIndex = HashMap::new();
        let mut avg_len = [0.0f64; NFIELDS];
        let n_docs = rows.len() as f64;

        for (id, title, aliases_json, body, _category, domain) in rows {
            let aliases = serde_json::from_str::<Vec<Value>>(&aliases_json)
                .map(|v| {
                    v.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            // ⚠️ 小节标题进 BM25 是**默认关**（`sectBm25On()` 缺省 false，正本 `text.mjs:12`
            //    记着实测净负收益），所以这里默认传空 —— 与正本默认行为一致。
            let sections = if sect_bm25_on() { section_titles(&body).join(" ") } else { String::new() };

            let f: [Vec<String>; NFIELDS] = [
                tokenize(&title),
                tokenize(&aliases),
                tokenize(&sections),
            ];
            let mut lens = [0.0f64; NFIELDS];
            for (i, toks) in f.iter().enumerate() {
                // MiniSearch 的 fieldLength 是**去重词数**
                let uniq: HashSet<&String> = toks.iter().collect();
                lens[i] = uniq.len() as f64;
                // `_avgFieldLength[fieldId]` 的增量式平均：先取旧平均，再 (avg*count+len)/(count+1)
                let count = docs.len() as f64;
                avg_len[i] = (avg_len[i] * count + lens[i]) / (count + 1.0);
                // 词频
                let mut tf: HashMap<String, f64> = HashMap::new();
                for t in toks.iter() {
                    *tf.entry(t.clone()).or_insert(0.0) += 1.0;
                }
                for (term, n) in tf {
                    index
                        .entry(term)
                        .or_default()
                        .entry(i)
                        .or_default()
                        .insert(id, n);
                }
            }
            docs.push(Doc { id, domain, lens });
        }
        // ⚠️ `avg_len` 的增量式平均在最后会等于"总长 / 文档数"吗？不完全 —— MiniSearch
        //    在**每个文档**上按字段各算一次，字段缺失（`fieldValue == null`）时**不调** addFieldLength。
        //    本实现里三个字段永远都存在（空串也算一个字段），与正本一致：
        //    正本把 `sections: ''` 也传进去了，所以三字段永远存在。
        Self {
            docs,
            index,
            avg_len,
            n_docs,
        }
    }

    /// `searchBM25(db, query, topK, {domains})` 的核心
    ///
    /// ⚠️ 只匹配**完整词**（`fuzzy: false, prefix: false`），与正本 searchOptions 一致。
    fn search(&self, query: &str, top_k: usize, domains: Option<&HashSet<String>>) -> Vec<(i64, f64)> {
        let terms = tokenize(query);
        if terms.is_empty() {
            return Vec::new();
        }
        // id → 累计分（OR 组合：任一 term 命中即保留，分数相加）
        let mut acc: HashMap<i64, f64> = HashMap::new();
        for term in terms.iter() {
            let Some(by_field) = self.index.get(term) else { continue };
            // `doc_freq`：该 term 命中的去重文档数（修正原先错用字段数 `by_field.len()` 导致 IDF 失真）
            let mut matching_doc_ids: HashSet<i64> = HashSet::new();
            for docs in by_field.values() {
                matching_doc_ids.extend(docs.keys().copied());
            }
            let doc_freq = matching_doc_ids.len() as f64;
            for (field_id, docs) in by_field.iter() {
                let boost = match *field_id {
                    0 => BOOST_TITLE,
                    1 => BOOST_ALIASES,
                    _ => BOOST_SECTIONS,
                };
                let avg = if self.avg_len[*field_id] > 0.0 { self.avg_len[*field_id] } else { 0.0 };
                for (id, tf) in docs.iter() {
                    // 域过滤在**这里**就下推（正本也是先搜再 filter，但 filter 在截断之前）
                    if let Some(ds) = domains {
                        let dom = self.docs.iter().find(|d| d.id == *id).map(|d| d.domain.as_str()).unwrap_or("memory");
                        if !ds.contains(dom) {
                            continue;
                        }
                    }
                    let fl = self
                        .docs
                        .iter()
                        .find(|d| d.id == *id)
                        .map(|d| d.lens[*field_id])
                        .unwrap_or(0.0);
                    let raw = bm25_score(*tf, doc_freq, self.n_docs, fl, avg);
                    *acc.entry(*id).or_insert(0.0) += boost * raw;
                }
            }
        }
        let mut v: Vec<(i64, f64)> = acc.into_iter().collect();
        // `results.sort(byScore)` —— 分数降序；并列时保持插入序（JS 的 Array.sort 稳定）
        v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        v.truncate(top_k);
        v
    }
}

/// `calcBM25Score`（`minisearch/dist/umd/index.js:1925`）
///
/// `idf·(d + tf·(k+1) / (tf + k·(1 - b + b·|d|/avgdl)))`
/// ⚠️ 注意它是 `d +`（常数加成），不是教科书那个 `tf·(k+1)/(...)`。
///    这是 MiniSearch 自己的一版，照抄。
fn bm25_score(tf: f64, matching_count: f64, total_count: f64, field_len: f64, avg_len: f64) -> f64 {
    let idf = (1.0 + (total_count - matching_count + 0.5) / (matching_count + 0.5)).ln();
    let denom = tf + BM25_K * (1.0 - BM25_B + BM25_B * if avg_len > 0.0 { field_len / avg_len } else { 0.0 });
    idf * (BM25_D + tf * (BM25_K + 1.0) / denom)
}

/// `sectBm25On()` —— `MEM3_SECT=1` 或 `MEM3_SECT_BM25=1`
fn sect_bm25_on() -> bool {
    fn on(k: &str) -> bool {
        std::env::var(k).map(|v| v == "1").unwrap_or(false)
    }
    on("MEM3_SECT") || on("MEM3_SECT_BM25")
}

/// `sectionTitles(text, {maxLines: 12, tail: 8})`（`lib/text.mjs:30`）
fn section_titles(text: &str) -> Vec<String> {
    section_titles_with(text, 12, 36, 8)
}

/// 给 `backfill::index_text` 用：向量侧的小节标题是 `{maxLines: 6, tail: 4}`
/// （正本 `text.mjs:71` 的 `sectionTitles(text, { maxLines: 6, tail: 4, ...opts })`）。
///
/// ⚠️ 两路的参数**不一样**（BM25 是 12/8、向量是 6/4），别"统一"成一个 ——
///    正本注释里记着这是个刻意的实测结论（索引文本一长，512 token 里主信号被稀释）。
pub fn section_titles_public(text: &str) -> Vec<String> {
    section_titles_with(text, 6, 36, 4)
}

fn section_titles_with(text: &str, max_lines: usize, max_chars: usize, tail: usize) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let t = raw.trim();
        // `/^#{2,6}\s*(\S.*)$/` —— `\s*` 允许「##标题」不带空格
        let hashes = t.chars().take_while(|c| *c == '#').count();
        if !(2..=6).contains(&hashes) {
            continue;
        }
        let rest: String = t.chars().skip(hashes).collect();
        let rest = rest.trim_start();
        if rest.is_empty() {
            continue;
        }
        let s: String = rest
            .chars()
            .filter(|c| !matches!(c, '*' | '`' | '>'))
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let s: String = s.chars().take(max_chars).collect();
        if s.chars().count() >= 3 && !all.contains(&s) {
            all.push(s);
        }
    }
    if all.len() <= max_lines {
        return all;
    }
    let head_count = max_lines.saturating_sub(tail);
    let mut picked: Vec<String> = all.iter().take(head_count).cloned().collect();
    picked.extend(all[all.len() - (max_lines - head_count)..].iter().cloned());
    let mut seen = HashSet::new();
    picked.retain(|s| seen.insert(s.clone()));
    picked
}

// ───────────────────────── 事实索引 ─────────────────────────

/// `isFactQuery(query)`（`lib/factindex.mjs:80`）
///
/// ⚠️ 保守原则：**宁可不走路由，也别误伤概念查询**。
///    错判的代价不对称 —— 把概念题当事实题只是少一路召回（BM25 还在），
///    把事实题当概念题会让向量噪声把真答案挤下去（实测 @5 从 74% 掉到 62%）。
pub fn is_fact_query(q: &str) -> bool {
    let s = q.trim();
    if s.is_empty() {
        return false;
    }
    // ① Windows 路径 `[A-Za-z]:\\`
    let cb: Vec<char> = s.chars().collect();
    for w in cb.windows(3) {
        if w[0].is_ascii_alphabetic() && w[1] == ':' && w[2] == '\\' {
            return true;
        }
    }
    // ② 反引号 `` `...` ``
    if s.contains('`') {
        let n = s.matches('`').count();
        if n >= 2 {
            return true;
        }
    }
    // ④ 可先于③判，容忍混中文：`\b[A-Z][A-Z0-9_]{2,}\b`
    if has_upper_ident(s) {
        return true;
    }
    // ⑤ `[/\\][\w.\-]+[/\\]` 分层路径形态
    let cs: Vec<char> = s.chars().collect();
    for i in 0..cs.len() {
        if cs[i] == '/' || cs[i] == '\\' {
            let mut j = i + 1;
            let mut n = 0;
            while j < cs.len() && (cs[j].is_alphanumeric() || cs[j] == '_' || cs[j] == '.' || cs[j] == '-') {
                j += 1;
                n += 1;
            }
            if n > 0 && j < cs.len() && (cs[j] == '/' || cs[j] == '\\') {
                return true;
            }
        }
    }
    // ③ 纯 ASCII：整体不含中文，且有 ≥1 个长度≥2 的字母数字 token
    let has_cjk = s.chars().any(|c| ('\u{4e00}'..='\u{9fa5}').contains(&c));
    if !has_cjk {
        let n = s
            .chars()
            .fold((0usize, 0usize), |(cnt, cur), c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    (cnt, cur + 1)
                } else {
                    (if cur >= 2 { cnt + 1 } else { cnt }, 0)
                }
            });
        let toks = if n.1 >= 2 { n.0 + 1 } else { n.0 };
        if toks >= 1 {
            return true;
        }
    }
    false
}

/// `\b[A-Z][A-Z0-9_]{2,}\b` —— 大写标识（EPERM / SESSDATA / WBI）
fn has_upper_ident(s: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let cs: Vec<char> = s.chars().collect();
    for i in 0..cs.len() {
        if cs[i] != 'A' && !cs[i].is_ascii_uppercase() {
            continue;
        }
        // 前边界
        if i > 0 && is_word(cs[i - 1]) {
            continue;
        }
        let mut j = i + 1;
        let mut n = 0;
        while j < cs.len() && (cs[j].is_ascii_uppercase() || cs[j].is_ascii_digit() || cs[j] == '_') {
            j += 1;
            n += 1;
        }
        // `[A-Z][A-Z0-9_]{2,}` ⇒ 大写字母后还要至少 2 个
        if n >= 2 && (j >= cs.len() || !is_word(cs[j])) {
            return true;
        }
    }
    false
}

/// `searchFacts(db, query, topK, {domains})` —— 只装 body 的索引
///
/// ⚠️ 正本用 MiniSearch 建在 `body` 单字段上，字段权重 `[1, 2]`（searchFacts 没传 boost），
///    所以这里就是单字段 BM25。
fn search_facts(
    db: &Connection,
    query: &str,
    top_k: usize,
    domains: Option<&HashSet<String>>,
) -> Vec<(i64, f64)> {
    let Ok(mut stmt) = db.prepare(
        "SELECT id, body, COALESCE(domain,'memory') FROM items
         WHERE status != 'archived' AND COALESCE(origin, '') <> 'pool'",
    ) else {
        return Vec::new();
    };
    let rows: Vec<(i64, String, String)> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1).unwrap_or(None).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_else(|_| "memory".into()),
            ))
        })
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    let terms = tokenize(query);
    if terms.is_empty() {
        return Vec::new();
    }
    // 先把每个文档的 body token 建一次（只在事实查询时走这条路，不必常驻缓存）
    let mut len_of: HashMap<i64, f64> = HashMap::new();
    let mut tf_of: HashMap<i64, HashMap<String, f64>> = HashMap::new();
    let mut df: HashMap<String, f64> = HashMap::new();
    let mut avg = 0.0f64;
    let mut n = 0.0f64;
    for (id, body, _dom) in rows.iter() {
        let toks = tokenize(body);
        let uniq: HashSet<&String> = toks.iter().collect();
        let l = uniq.len() as f64;
        avg = (avg * n + l) / (n + 1.0);
        n += 1.0;
        len_of.insert(*id, l);
        let mut tf: HashMap<String, f64> = HashMap::new();
        for t in toks {
            *tf.entry(t).or_insert(0.0) += 1.0;
        }
        let seen: HashSet<String> = tf.keys().cloned().collect();
        for t in seen {
            *df.entry(t).or_insert(0.0) += 1.0;
        }
        tf_of.insert(*id, tf);
    }

    let mut acc: HashMap<i64, f64> = HashMap::new();
    for term in terms.iter() {
        let matching = df.get(term).copied().unwrap_or(0.0);
        if matching == 0.0 {
            continue;
        }
        for (id, tf_map) in tf_of.iter() {
            let Some(tf) = tf_map.get(term) else { continue };
            if let Some(ds) = domains {
                let dom = rows
                    .iter()
                    .find(|(i, _, _)| i == id)
                    .map(|(_, _, d)| d.as_str())
                    .unwrap_or("memory");
                if !ds.contains(dom) {
                    continue;
                }
            }
            let fl = len_of.get(id).copied().unwrap_or(0.0);
            *acc.entry(*id).or_insert(0.0) += bm25_score(*tf, matching, n, fl, avg);
        }
    }
    let mut v: Vec<(i64, f64)> = acc.into_iter().collect();
    v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    v.truncate(top_k);
    v
}

/// `searchBM25(db, query, topK, {routeFacts})` 的完整路：概念路 + （事实查询时）facts 路 RRF 合并
///
/// ⚠️ 合并用的是**两套不同的 RRF 常数**（正本如此）：
///    首路 `1/(60+i+1)`，facts 路 `W/(60+rank)` —— 那个 +1 让首路最多 1/61 而 facts 最多 50/61，
///    所以事实查询时 facts 路基本主导。这是调参调出来的，不是笔误，别"统一"成一个。
fn search_bm25_route(
    db: &Connection,
    bm: &Bm25,
    query: &str,
    top_k: usize,
    domains: Option<&HashSet<String>>,
    route_facts: bool,
) -> Vec<(i64, f64)> {
    let mut hits = bm.search(query, top_k, domains);
    if route_facts && is_fact_query(query) {
        let scope = top_k.max(50);
        let facts = search_facts(db, query, scope, domains);
        let mut acc: HashMap<i64, f64> = HashMap::new();
        for (i, (id, _score)) in hits.iter().take(scope).enumerate() {
            acc.insert(*id, 1.0 / (60.0 + i as f64 + 1.0));
        }
        for (rank0, (id, _s)) in facts.iter().enumerate() {
            let rr = FACTS_W / (60.0 + (rank0 + 1) as f64);
            *acc.entry(*id).or_insert(0.0) += rr;
        }
        let mut merged: Vec<(i64, f64)> = acc.into_iter().collect();
        merged.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        hits = merged;
    }
    hits.truncate(top_k);
    hits
}

// ───────────────────────── 向量路 ─────────────────────────

/// `searchVector(db, query, topK, {domains})`
///
/// 返回 `(id, score)`；拿不到编码能力时**返回空**（不是报错），
/// 由调用方退化成纯 BM25 —— 正本 `searchVector` 的 try/catch 就是这个语义。
fn search_vector(
    db: &Connection,
    data_root: &std::path::Path,
    models_root: &std::path::Path,
    query: &str,
    top_k: usize,
    domains: Option<&HashSet<String>>,
) -> Vec<(i64, f64)> {
    let mut out = Vec::new();
    let qv = match crate::encoder::encode(data_root, models_root, query) {
        Ok(v) => v,
        Err(_) => return out,
    };
    let Ok(rows) = crate::vector::load_vectors(db) else {
        return out;
    };
    // ⚠️ 域过滤：这里没有域列，所以先从 items 拿一份 id→domain 映射。
    //    `load_vectors` 已经把 pool 与 archived 掐掉了（规则 ①）。
    let mut dom_of: HashMap<i64, String> = HashMap::new();
    if let Ok(mut stmt) = db.prepare("SELECT id, COALESCE(domain,'memory') FROM items") {
        if let Ok(m) = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))) {
            for (id, d) in m.flatten() {
                dom_of.insert(id, d);
            }
        }
    }
    let mut scored: Vec<(i64, f64)> = rows
        .iter()
        .map(|r| (r.id, crate::vector::cosine(&qv, &r.vec) as f64))
        .collect();
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    for (id, s) in scored {
        if out.len() >= top_k {
            break;
        }
        if let Some(ds) = domains {
            let d = dom_of.get(&id).map(|s| s.as_str()).unwrap_or("memory");
            if !ds.contains(d) {
                continue;
            }
        }
        out.push((id, s));
    }
    out
}

// ───────────────────────── superseded 分区 ─────────────────────────

/// `applySupersededRank(list, opts)`（`lib/recall.mjs:135`）
///
/// ⚠️ 为什么是**分区**而不是乘系数（正本踩过，写得很清楚）：
///    三种检索路的分数尺度完全不同（余弦 0~1、RRF ~0.03、BM25 0~250），
///    固定倍数不可能在三处都"刚好压到后面一点"。
///    实测：227 已被取代但只 230 字 ⇒ BM25 226.79；4048 是 1106 字 ⇒ 20.30。
///    乘 0.5 之后 227 还有 113.4，照样压着 20.3 ⇒ 合并等于白做。
///
/// ⚠️ 而且它**幂等**（调两次结果一样），系数法调两次会变 0.25。
fn order_by_superseded(list: Vec<SearchHit>, latest_only: bool) -> Vec<SearchHit> {
    let mut actives: Vec<SearchHit> = Vec::new();
    let mut olds: Vec<SearchHit> = Vec::new();
    for mut o in list {
        if o.status != "superseded" {
            actives.push(o);
            continue;
        }
        if latest_only {
            continue; // 显式要"只要最新的" ⇒ 剔掉
        }
        o.superseded = true;
        olds.push(o);
    }
    actives.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    olds.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    actives.extend(olds);
    actives
}

/// 检索中间态：只留**下游真会读**的三个字段。
///
/// ⚠️ 为什么不多留点：`multi` 的四组结果最终都由 `brief_with_stale` 从库里
///    重新取（它要 `summary`/`verified_at` 这些检索路不带的列），
///    所以这里搬整行没人读，反而给"两份元数据不一致"留了机会。
///
/// `category` 是唯一例外 —— `sameCategory` 那一组要拿 related 第一条的类目
/// 当线索（正本 `if (!sameCatName && rel.length) sameCatName = rel[0].category`）。
#[derive(Clone, Default)]
struct SearchHit {
    id: i64,
    category: String,
    status: String,
    score: f64,
    superseded: bool,
}

// ───────────────────────── MMR ─────────────────────────

/// `mmr(candidates, simFn, lambda, topK)`（`hybrid.mjs:mmr`）
///
/// `λ·sim(q,d) − (1−λ)·max sim(d, 已选)`，逐轮挑边际收益最高的。
fn mmr(cands: &[(i64, f64)], sim: &dyn Fn(i64, i64) -> f64, lambda: f64, top_k: usize) -> Vec<i64> {
    let mut selected: Vec<i64> = Vec::new();
    let mut pool: Vec<(i64, f64)> = cands.to_vec();
    while selected.len() < top_k && !pool.is_empty() {
        let mut best_idx = 0usize;
        let mut best = f64::NEG_INFINITY;
        for (i, (id, s)) in pool.iter().enumerate() {
            let mut max_sim = 0.0f64;
            for sid in selected.iter() {
                let v = sim(*id, *sid);
                if v > max_sim {
                    max_sim = v;
                }
            }
            let score = lambda * s - (1.0 - lambda) * max_sim;
            if score > best {
                best = score;
                best_idx = i;
            }
        }
        let pick = pool.remove(best_idx);
        selected.push(pick.0);
    }
    selected
}

// ───────────────────────── 组装 ─────────────────────────

/// `makeSummaryHead(summary, 40)`（`lib/text.mjs:84`）
fn make_summary_head(summary: &str, max_len: usize) -> String {
    let s: String = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim().to_string();
    if s.is_empty() {
        return String::new();
    }
    // `/[，。；;！!？?\n：]/`
    let sep = |c: char| matches!(c, '，' | '。' | '；' | ';' | '！' | '!' | '？' | '?' | '\n' | '：');
    let parts: Vec<&str> = s.split(sep).collect();
    let mut head = parts.first().map(|x| x.trim().to_string()).unwrap_or_default();
    let mut k = 1;
    while k < parts.len() && head.chars().count() < 20 {
        let next = parts[k].trim();
        if !next.is_empty() {
            head = if head.is_empty() { next.to_string() } else { format!("{head}，{next}") };
            if head.chars().count() > max_len {
                break;
            }
        }
        k += 1;
    }
    if head.chars().count() <= max_len {
        return head;
    }
    let seg: String = head.chars().take(max_len).collect();
    // 超长：先在限额内找自然断点收尾
    let mut best: Option<usize> = None;
    for (i, c) in seg.char_indices() {
        if matches!(c, '：' | '、' | '（' | '／' | ' ') {
            best = Some(i);
        }
    }
    match best {
        Some(i) if seg[..i].chars().count() as f64 >= (max_len as f64 * 0.6).floor() => seg[..i].to_string(),
        _ => seg,
    }
}

fn jnum4(v: f64) -> Value {
    let r = (v * 10_000.0).round() / 10_000.0;
    jnum(r)
}

fn jnum(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.007_199_254_740_992e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// `searchMulti(db, query, {perGroup, categoryHint, domain})` 的对外入口
pub fn search_multi(
    db: &Connection,
    data_root: &std::path::Path,
    models_root: &std::path::Path,
    query: &str,
    per_group: usize,
    category_hint: Option<&str>,
    domain: &str,
) -> Value {
    let t0 = std::time::Instant::now();
    let now = chrono::Local::now().timestamp_millis();

    // ⭐ 分域条件：`domain === 'all'` 时不加过滤
    let domains: Option<HashSet<String>> = if domain == "all" {
        None
    } else {
        Some([domain.to_string()].into_iter().collect())
    };

    // 概念索引（一次建好，四组共用）
    let bm = build_bm25(db);

    // ① 相关：向量 + BM25 + RRF（域已在召回层筛掉，这里只截断）
    let rel_raw = search_hybrid(db, &bm, data_root, models_root, query, per_group * 4, domains.as_ref(), false, 0.7);
    let rel: Vec<SearchHit> = rel_raw.iter().take(per_group).cloned().collect();
    let rel_ids: Vec<i64> = rel.iter().map(|x| x.id).collect();
    let rel_score: HashMap<i64, f64> = rel.iter().map(|x| (x.id, x.score)).collect();

    // ② 多样：MMR 去冗余
    let div_raw = search_hybrid(db, &bm, data_root, models_root, query, per_group * 4, domains.as_ref(), true, 0.7);
    let div_ids: Vec<i64> = div_raw.iter().take(per_group).map(|x| x.id).collect();

    // ③ 最近：最近写库/更新的（不是"最像"，是"最近动过"）
    let dom_filter = if domain == "all" { "" } else { "AND COALESCE(domain,'memory') = ?" };
    let recent_sql = format!(
        "SELECT id FROM items WHERE status != 'archived' {dom_filter}
         ORDER BY COALESCE(verified_at, indexed_at) DESC, id DESC LIMIT ?"
    );
    let recent_ids: Vec<i64> = {
        let mut out = Vec::new();
        if let Ok(mut stmt) = db.prepare(&recent_sql) {
            let lim = per_group as i64;
            let mapped = if domain == "all" {
                stmt.query_map([lim], |r| r.get::<_, i64>(0))
                    .map(|it| it.flatten().collect())
            } else {
                stmt.query_map(rusqlite::params![domain, lim], |r| r.get::<_, i64>(0))
                    .map(|it| it.flatten().collect())
            };
            if let Ok(v) = mapped {
                out = v;
            }
        }
        out
    };

    // ④ 同类：最像的那条的类目，再把这个类目里的其它条目列出来
    let mut same_cat: Vec<i64> = Vec::new();
    let mut same_cat_name: Option<String> = category_hint.map(String::from);
    if same_cat_name.is_none() && !rel.is_empty() {
        same_cat_name = Some(rel[0].category.clone());
    }
    if let Some(ref name) = same_cat_name {
        let sql = format!(
            "SELECT id FROM items WHERE category = ? AND status != 'archived' {dom_filter}
             ORDER BY COALESCE(verified_at, indexed_at) DESC, id DESC LIMIT ?"
        );
        let lim = (per_group + rel_ids.len()) as i64;
        if let Ok(mut stmt) = db.prepare(&sql) {
            let mapped = if domain == "all" {
                stmt.query_map(rusqlite::params![name, lim], |r| r.get::<_, i64>(0))
                    .map(|it| it.flatten().collect::<Vec<i64>>())
            } else {
                stmt.query_map(rusqlite::params![name, domain, lim], |r| r.get::<_, i64>(0))
                    .map(|it| it.flatten().collect::<Vec<i64>>())
            };
            if let Ok(rows) = mapped {
                // 排掉已经在 related 里出现过的，避免四组全是同几条
                same_cat = rows
                    .into_iter()
                    .filter(|id| !rel_ids.contains(id))
                    .take(per_group)
                    .collect();
            }
        }
    }

    let same_items = brief_with_stale(db, &same_cat, None, now);
    let same_cat_seq = same_items
        .first()
        .and_then(|v| v.get("catSeq"))
        .and_then(|v| v.as_i64());

    json!({
        "query": query,
        "tookMs": t0.elapsed().as_millis() as i64,
        "related": brief_with_stale(db, &rel_ids, Some(&rel_score), now),
        "diverse": brief_with_stale(db, &div_ids, None, now),
        "recent": brief_with_stale(db, &recent_ids, None, now),
        "sameCategory": {
            "category": same_cat_name,
            "categorySeq": same_cat_seq,
            "items": same_items,
        },
        "note": "每组只给标题+类目+摘要头；要看完整摘要 /card?id=，要看正文 /get?id=",
    })
}

/// `brief(db, ids, scoreOf)`（`lib/multi.mjs:22`）
///
/// ⚠️ 返回**只给标题+类目+摘要头**，绝不给正文 —— 用户 2026-10-31 定的分层。
///
/// ⚠️ `stale` 的判据照抄正本：`verified_at == null || days >= 30`。
///    `days` 为 null（从没核过）时也给 null，不是 0 —— 0 会被读成"刚核过"。
///
/// ⚠️⚠️ 2026-12-06 修（测试抓到的真 bug）：第一版把 `verified_at`（第 6 列）
///    的顺序号直接当成了 `catSeq`（那是第 7 列，`c.seq`），于是 `catSeq` 实际
///    返回的是**验证时间的时间戳**，`stale` 又用另一次查询去补 —— 同一个字段
///    两个来源，而且其中一个错得看不出来（都是数字）。
///    ⇒ 现在一次查全，`catSeq` 与 `verified_at` 各归各位。
fn brief_with_stale(db: &Connection, ids: &[i64], scores: Option<&HashMap<i64, f64>>, now_ms: i64) -> Vec<Value> {
    if ids.is_empty() {
        return Vec::new();
    }
    struct Row {
        title: String,
        category: String,
        summary: String,
        summary_head: String,
        /// `c.seq` —— 类目编号（没登记过类目时是 NULL）
        cat_seq: Option<i64>,
        /// `i.verified_at`
        verified_at: Option<i64>,
    }
    let ph = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT i.id, i.title, i.category, i.summary, i.summary_head, c.seq AS catSeq,
                i.verified_at
         FROM items i LEFT JOIN categories c ON c.name = i.category
         WHERE i.id IN ({ph})"
    );
    let Ok(mut stmt) = db.prepare(&sql) else { return Vec::new() };
    let params: Vec<&dyn rusqlite::ToSql> = ids.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    let Ok(rows) = stmt.query_map(params.as_slice(), |r| {
        Ok((
            r.get::<_, i64>(0)?,
            Row {
                title: r.get::<_, Option<String>>(1).unwrap_or(None).unwrap_or_default(),
                category: r.get::<_, Option<String>>(2).unwrap_or(None).unwrap_or_default(),
                summary: r.get::<_, Option<String>>(3).unwrap_or(None).unwrap_or_default(),
                summary_head: r.get::<_, Option<String>>(4).unwrap_or(None).unwrap_or_default(),
                cat_seq: r.get::<_, Option<i64>>(5).unwrap_or(None),
                verified_at: r.get::<_, Option<i64>>(6).unwrap_or(None),
            },
        ))
    }) else {
        return Vec::new();
    };
    let mut by_id: HashMap<i64, Row> = HashMap::new();
    for (id, row) in rows.flatten() {
        by_id.insert(id, row);
    }
    let mut out = Vec::new();
    // ⚠️ 保持传入的 ids 顺序（正本 `ids.map(...)`），不是按 id 排
    for id in ids {
        let Some(row) = by_id.get(id) else { continue };
        // `let h = r.summary_head; if (!h) h = makeSummaryHead(r.summary)`
        let h = if row.summary_head.is_empty() {
            make_summary_head(&row.summary, 40)
        } else {
            row.summary_head.clone()
        };
        let head_norm = h.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut obj = serde_json::Map::new();
        obj.insert("id".into(), json!(id));
        obj.insert("catSeq".into(), json!(row.cat_seq));
        obj.insert("category".into(), json!(row.category));
        obj.insert("title".into(), json!(row.title));
        obj.insert("head".into(), json!(head_norm));
        // ⭐ 老条目提示：别把过期结论当现在的事实用
        //    `const days = verified_at == null ? null : Math.floor((Date.now()-v)/86400000)`
        let (stale, age) = match row.verified_at {
            Some(v) => {
                let days = (now_ms - v) / 86_400_000;
                (days >= 30, json!(days))
            }
            None => (true, Value::Null),
        };
        obj.insert("stale".into(), json!(stale));
        obj.insert("staleAgeDays".into(), age);
        if let Some(m) = scores {
            obj.insert("score".into(), jnum4(m.get(id).copied().unwrap_or(0.0)));
        }
        out.push(Value::Object(obj));
    }
    out
}

fn build_bm25(db: &Connection) -> Bm25 {
    let mut rows = Vec::new();
    if let Ok(mut stmt) = db.prepare(
        "SELECT id, COALESCE(title,''), COALESCE(aliases,'[]'), COALESCE(body,''),
                COALESCE(category,''), COALESCE(domain,'memory')
         FROM items WHERE status != 'archived' AND COALESCE(origin, '') <> 'pool'",
    ) {
        if let Ok(it) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        }) {
            rows = it.flatten().collect();
        }
    }
    Bm25::build(rows)
}

/// `searchHybrid(db, query, topK, {useMMR, lambda, domains})`
fn search_hybrid(
    db: &Connection,
    bm: &Bm25,
    data_root: &std::path::Path,
    models_root: &std::path::Path,
    query: &str,
    top_k: usize,
    domains: Option<&HashSet<String>>,
    use_mmr: bool,
    lambda: f64,
) -> Vec<SearchHit> {
    let scope = top_k.max(20);

    // ⭐ 事实式查询**跳过向量路**（规则 ③）
    let fact_query = is_fact_query(query);

    let mut out: Vec<SearchHit> = if fact_query {
        let bm_hits = search_bm25_route(db, bm, query, scope, domains, true);
        let score_by_id: HashMap<i64, f64> = bm_hits.iter().copied().collect();
        let mut hits = hydrate(db, &bm_hits.iter().map(|(id, _)| *id).collect::<Vec<_>>());
        for h in hits.iter_mut() {
            h.score = score_by_id.get(&h.id).copied().unwrap_or(0.0);
        }
        hits
    } else {
        // ① 向量路
        let vec_hits = search_vector(db, data_root, models_root, query, scope, domains);
        // ② BM25 路
        let bm_hits = search_bm25_route(db, bm, query, scope, domains, true);
        // ③ RRF 融合：`score = Σ 1/(k + rank)`
        //
        // ⚠️ 只累加分数，不记"哪几路命中"：那个 `sources` 字段在正本里
        //    只出现在两处 —— `/recall` 的回执里给下游看、以及测试拿来验融合。
        //    `/multi` 的 brief 把它丢了（`lib/multi.mjs` 没读 `sources`），
        //    所以在这一层留它是死数据。
        let mut acc: HashMap<i64, f64> = HashMap::new();
        for (i, (id, _)) in vec_hits.iter().enumerate() {
            *acc.entry(*id).or_insert(0.0) += 1.0 / (RRF_K + (i + 1) as f64);
        }
        for (i, (id, _)) in bm_hits.iter().enumerate() {
            *acc.entry(*id).or_insert(0.0) += 1.0 / (RRF_K + (i + 1) as f64);
        }
        let mut fused: Vec<(i64, f64)> = acc.into_iter().collect();
        fused.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let score_by_id: HashMap<i64, f64> = fused.iter().copied().collect();
        let ids: Vec<i64> = fused.iter().map(|(id, _)| *id).collect();
        let mut hits = hydrate(db, &ids);
        for h in hits.iter_mut() {
            if let Some(&s) = score_by_id.get(&h.id) {
                h.score = s;
            }
        }
        hits
    };

    // ⑥ 可选 MMR（用向量余弦做条目间相似度）
    if use_mmr && out.len() > 1 {
        if let Ok(qv) = crate::encoder::encode(data_root, models_root, query) {
            if let Ok(rows) = crate::vector::load_vectors(db) {
                let mut vec_of: HashMap<i64, Vec<f32>> = HashMap::new();
                for r in rows.iter() {
                    vec_of.insert(r.id, r.vec.clone());
                }
                let sim = |a: i64, b: i64| -> f64 {
                    match (vec_of.get(&a), vec_of.get(&b)) {
                        (Some(x), Some(y)) => crate::vector::cosine(x, y) as f64,
                        _ => 0.0,
                    }
                };
                let cands: Vec<(i64, f64)> = out
                    .iter()
                    .map(|o| {
                        let s = vec_of
                            .get(&o.id)
                            .map(|v| crate::vector::cosine(&qv, v) as f64)
                            .unwrap_or(0.0);
                        (o.id, s)
                    })
                    .collect();
                let picked = mmr(&cands, &sim, lambda, top_k);
                let by_id: HashMap<i64, SearchHit> = out.iter().map(|o| (o.id, o.clone())).collect();
                out = picked.into_iter().filter_map(|id| by_id.get(&id).cloned()).collect();
            }
        }
    }

    // ⑦ superseded 分区（必须最后一道：放到 MMR 之后，避免 MMR 把 superseded 重新排到 active 前面）
    out = order_by_superseded(out, false);

    out.truncate(top_k);
    out
}

/// 补元数据：`SELECT ... FROM items i LEFT JOIN categories c` 那一段
fn hydrate(db: &Connection, ids: &[i64]) -> Vec<SearchHit> {
    if ids.is_empty() {
        return Vec::new();
    }
    let ph = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT i.id, COALESCE(i.category,''), COALESCE(i.status,'active')
         FROM items i
         WHERE i.id IN ({ph})"
    );
    let Ok(mut stmt) = db.prepare(&sql) else { return Vec::new() };
    let params: Vec<&dyn rusqlite::ToSql> = ids.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
    let Ok(rows) = stmt.query_map(params.as_slice(), |r| {
        Ok(SearchHit {
            id: r.get::<_, i64>(0)?,
            category: r.get::<_, String>(1)?,
            status: r.get::<_, String>(2).unwrap_or_else(|_| "active".into()),
            ..Default::default()
        })
    }) else {
        return Vec::new();
    };
    // ⚠️ 保持传入的 ids 顺序（融合结果的名次就是重要性）
    let mut by_id: HashMap<i64, SearchHit> = HashMap::new();
    for h in rows.flatten() {
        by_id.insert(h.id, h);
    }
    ids.iter().filter_map(|id| by_id.get(id).cloned()).collect()
}

/// `limit` 参数：`Math.min(Number(body.perGroup || q || 5), 20)`
///
/// ⚠️ 交给 `jscompat::limit_arg` 算（NaN 的坑在那边踩过并钉住了）。
pub fn parse_per_group(raw: Option<&str>) -> Result<i64, ()> {
    let n = raw.filter(|s| !s.is_empty()).map(|s| js_number(s).unwrap_or(f64::NAN));
    crate::jscompat::limit_arg(n.as_ref(), 5.0, Some(20.0))
}

/// `/budget` 专用的混合检索出口（正本 `index.mjs:685` 那次 `searchHybrid(db, q, defaultTopK, {domains:['memory']})`）。
///
/// ⚠️ 为什么要在 `multi.rs` 里开这个口，而不是在 budget 那边重写一遍检索：
///    `/budget` 报的 `estimateChars` / `packedKept` 都是**按融合名次从前往后装**算出来的，
///    名次一变数字就全变。自己再拼一条"差不多的检索"等于造第二套名次 ——
///    那种差异不报错，只会让 `/budget` 报的预算跟 `/recall` 的真实行为对不上。
///
/// 返回 `{id, title, category, categorySeq, head}`，**严格保持融合名次**。
pub fn hybrid_meta_for_budget(
    db: &Connection,
    data_root: &std::path::Path,
    models_root: &std::path::Path,
    query: &str,
    top_k: usize,
) -> Vec<Value> {
    let bm = build_bm25(db);
    // 正本：`{ domains: ['memory'] }` —— 预算只按记忆域试算，交接不算进去。
    let domains: HashSet<String> = ["memory".to_string()].into_iter().collect();
    let hits = search_hybrid(
        db,
        &bm,
        data_root,
        models_root,
        query,
        top_k,
        Some(&domains),
        false,
        0.7,
    );
    if hits.is_empty() {
        return Vec::new();
    }
    let ids: Vec<i64> = hits.iter().map(|h| h.id).collect();
    let ph = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT i.id, COALESCE(i.title,''), COALESCE(i.category,''),
                c.seq AS catSeq, COALESCE(i.summary_head,'')
         FROM items i LEFT JOIN categories c ON c.name = i.category
         WHERE i.id IN ({ph})"
    );
    let mut meta: HashMap<i64, (String, String, Option<i64>, String)> = HashMap::new();
    if let Ok(mut stmt) = db.prepare(&sql) {
        let params: Vec<&dyn rusqlite::ToSql> = ids.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
        if let Ok(rows) = stmt.query_map(params.as_slice(), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<i64>>(3).unwrap_or(None),
                r.get::<_, String>(4)?,
            ))
        }) {
            for row in rows.flatten() {
                meta.insert(row.0, (row.1, row.2, row.3, row.4));
            }
        }
    }
    ids.iter()
        .filter_map(|id| {
            let (title, category, cat_seq, head) = meta.get(id)?.clone();
            Some(json!({
                "id": id,
                "title": title,
                "category": category,
                "categorySeq": cat_seq,
                "head": head,
            }))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, rel TEXT, title TEXT, category TEXT,
                summary TEXT, summary_head TEXT, body TEXT, aliases TEXT, mtime TEXT,
                status TEXT DEFAULT 'active', domain TEXT DEFAULT 'memory',
                origin TEXT, verified_at INTEGER, indexed_at INTEGER DEFAULT 0);
             CREATE TABLE categories (seq INTEGER PRIMARY KEY, name TEXT UNIQUE);
             CREATE TABLE heat (item_id INTEGER PRIMARY KEY);
             CREATE TABLE vectors (item_id INTEGER PRIMARY KEY, dim INTEGER, vec BLOB);",
        )
        .unwrap();
        c
    }

    fn add(c: &Connection, id: i64, title: &str, body: &str, cat: &str, domain: &str) {
        c.execute(
            "INSERT INTO items (id, rel, title, category, summary, body, aliases, status, domain, indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, '[]', 'active', ?7, 1)",
            rusqlite::params![id, format!("mem://{cat}/{title}"), title, cat, format!("{title} 的摘要"), body, domain],
        )
        .unwrap();
    }

    #[test]
    fn 分词与正本同口径() {
        // 英文/数字按词（≥2），中文 2-gram，单字中文单独进
        let t = tokenize("DSH_HOME 读取");
        assert!(t.contains(&"dsh_home".to_string()), "英文词丢了：{t:?}");
        assert!(t.contains(&"读取".to_string()), "中文 bigram 丢了：{t:?}");
        // 单字符英文不进（`length >= 2`）
        assert!(!tokenize("a b").iter().any(|x| x == "a"), "单字符英文不该进索引");
        // 单字中文要保留
        assert_eq!(tokenize("鱼"), vec!["鱼".to_string()]);
    }

    #[test]
    fn 事实查询认得出来且不误伤概念题() {
        for q in ["D:/统一控制台/README.md", "`DSH_HOME`", "EPERM 怎么解决", "a/b/c", "sandbox"] {
            assert!(is_fact_query(q), "「{q}」应当判成事实查询");
        }
        // ⚠️ 反向：含中文的正常问句不该被路由（误伤的代价最大）
        for q in ["怎么做好共情", "记忆的分层思路", "设计上的取舍"] {
            assert!(!is_fact_query(q), "「{q}」被误判成事实查询了");
        }
    }

    #[test]
    fn bm25_分数与_minisearch_同式() {
        // 手算：idf = ln(1 + (2-1+0.5)/(1+0.5))；tf=1、k=1.2、b=0.7、d=0.5
        // 让 field_len == avg_len ⇒ 分母 = 1 + 1.2*(1-0.7+0.7*1) = 1+1.2 = 2.2
        let s = bm25_score(1.0, 1.0, 2.0, 3.0, 3.0);
        let idf: f64 = (1.0_f64 + (2.0 - 1.0 + 0.5) / (1.0 + 0.5)).ln();
        let want = idf * (0.5 + 1.0 * 2.2 / 2.2);
        assert!((s - want).abs() < 1e-12, "BM25 公式抄错了：{s} vs {want}");
        // 词频越高分越高（同一文档长度）
        assert!(bm25_score(3.0, 1.0, 10.0, 5.0, 5.0) > bm25_score(1.0, 1.0, 10.0, 5.0, 5.0));
        // 文档越长分越低（长文档归一化）
        assert!(bm25_score(1.0, 1.0, 10.0, 50.0, 10.0) < bm25_score(1.0, 1.0, 10.0, 10.0, 10.0));
    }

    #[test]
    fn 竞争档不进任何检索路() {
        // 规则 ① —— 池子占全库 83%，漏一条口子就把静态层淹掉
        let db = memdb();
        // ⚠️ 关键词要放在**标题/别名**里：BM25 的字段是 title+aliases+sections，
        //    正文只进事实索引（正本刻意这么分，见 factindex.mjs 头注释）。
        add(&db, 1, "sandbox 报错", "EPERM 的解法", "坑", "memory");
        db.execute(
            "INSERT INTO items (id, rel, title, category, body, aliases, status, domain, origin, indexed_at)
             VALUES (2, 'mem://pool/x', 'sandbox 池子', '池子', 'EPERM 的解法', '[]', 'active', 'memory', 'pool', 1)",
            [],
        )
        .unwrap();
        let bm = build_bm25(&db);
        let hits = bm.search("sandbox", 10, None);
        let ids: Vec<i64> = hits.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, vec![1], "竞争档混进 BM25 索引了：{ids:?}");

        // facts 路（装的是 body）也要掐
        let db2 = memdb();
        add(&db2, 1, "甲", "sandbox EPERM 的解法", "坑", "memory");
        db2.execute(
            "INSERT INTO items (id, rel, title, category, body, aliases, status, domain, origin, indexed_at)
             VALUES (2, 'mem://pool/y', '乙', '池子', 'sandbox EPERM 的解法', '[]', 'active', 'memory', 'pool', 1)",
            [],
        )
        .unwrap();
        let f = search_facts(&db2, "sandbox", 10, None);
        assert_eq!(f.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![1], "竞争档混进事实索引了");
    }

    #[test]
    fn 归档条目也不进检索() {
        let db = memdb();
        add(&db, 1, "sandbox 在架", "正文", "坑", "memory");
        db.execute("UPDATE items SET status='archived' WHERE id=1", []).unwrap();
        let bm = build_bm25(&db);
        assert!(bm.search("sandbox", 10, None).is_empty(), "归档条目进索引了");
    }

    #[test]
    fn 域过滤在召回层就生效() {
        let db = memdb();
        add(&db, 1, "sandbox 记忆条目", "正文", "坑", "memory");
        add(&db, 2, "sandbox 交接条目", "正文", "交接\\ws", "handover");
        let bm = build_bm25(&db);
        let only_mem: HashSet<String> = ["memory".to_string()].into_iter().collect();
        let hits = bm.search("sandbox", 10, Some(&only_mem));
        assert_eq!(hits.len(), 1, "域过滤没生效：{hits:?}");
        assert_eq!(hits[0].0, 1);
        // 不传域就是全要
        assert_eq!(bm.search("sandbox", 10, None).len(), 2);
    }

    #[test]
    fn 已被取代的排到最后但不剔掉() {
        // 规则 ② —— 原文永不销毁，只是排序靠后
        let mk = |id: i64, status: &str, score: f64| SearchHit {
            id,
            status: status.into(),
            score,
            ..Default::default()
        };
        let list = vec![mk(1, "superseded", 100.0), mk(2, "active", 1.0)];
        let r = order_by_superseded(list, false);
        assert_eq!(r.len(), 2, "旧条目被剔掉了（应当保留）");
        assert_eq!(r[0].id, 2, "active 应当排前面");
        assert!(r[1].superseded, "旧条目没被标出来");
        // latest_only 时才剔
        let list2 = vec![mk(1, "superseded", 100.0), mk(2, "active", 1.0)];
        assert_eq!(order_by_superseded(list2, true).len(), 1);
    }

    #[test]
    fn 分区与分数尺度无关且幂等() {
        // ⚠️ 这条是正本踩过的坑：用系数法时 BM25 的 226 分乘 0.5 还压着 20 分。
        //    分区法必须在任何尺度下都成立，且调两次结果一样。
        let mk = |id: i64, st: &str, s: f64| SearchHit { id, status: st.into(), score: s, ..Default::default() };
        let list = vec![mk(1, "superseded", 226.79), mk(2, "active", 20.30)];
        let once = order_by_superseded(list.clone(), false);
        assert_eq!(once[0].id, 2, "BM25 大分数下的分区失效了");
        let twice = order_by_superseded(once.clone(), false);
        assert_eq!(twice.iter().map(|h| h.id).collect::<Vec<_>>(), once.iter().map(|h| h.id).collect::<Vec<_>>());
    }

    #[test]
    fn mmr_按正本公式挑() {
        // ⚠️ 期望值来自 **Node 跑正本 `mmr()` 实算**，不是照抄我自己的输出。
        //    实测：候选 [{1,sim:1.0},{2,sim:0.99},{3,sim:0.5}]、λ=0.7、topK=2
        //    Node 返回 **[1,2]** —— 因为第 2 轮时
        //        1 已被选走；剩 2 与 3
        //        score(2) = 0.7*0.99 - 0.3*0.99 = 0.3960
        //        score(3) = 0.7*0.50 - 0.3*0.00 = 0.3500
        //    ⇒ 2 仍然赢。也就是说：λ=0.7 时 0.49 的相似度差还压不倒 0.35 的相关度差。
        //    我第一版期望 [1,3] 是**想当然**（以为"去冗余"就该避开像的那条），已按实算改正。
        let sim = |a: i64, b: i64| -> f64 {
            match (a, b) {
                (1, 2) | (2, 1) => 0.99,
                _ => 0.0,
            }
        };
        let cands = vec![(1i64, 1.0f64), (2, 0.99), (3, 0.5)];
        assert_eq!(mmr(&cands, &sim, 0.7, 2), vec![1, 2]);

        // 判据要能区分正反：把 λ 降到 0.3（更看重"不像"），同样的候选就该选 3
        assert_eq!(mmr(&cands, &sim, 0.3, 2), vec![1, 3], "λ 变了结果没变，说明 λ 没起作用");
    }

    #[test]
    fn 摘要头与正本切法一致() {
        // 太短就接着往下并（"`Start-Process`" 这种头判断不了任何事）
        let h = make_summary_head("`Start-Process` 起的进程活不过那条命令，常驻服务必须用后台作业起", 40);
        assert_eq!(h, "`Start-Process` 起的进程活不过那条命令");
        // 空摘要回空串
        assert_eq!(make_summary_head("", 40), "");
        // 超长要有上限
        let long = "啊".repeat(100);
        assert!(make_summary_head(&long, 40).chars().count() <= 40);
    }

    #[test]
    fn 小节标题两种写法都认() {
        let t = "##标题一\n## 标题二\n# 一级不算\n###  标题三";
        let s = section_titles_with(t, 12, 36, 8);
        assert!(s.contains(&"标题一".to_string()), "「##标题」不带空格的写法漏了：{s:?}");
        assert!(s.contains(&"标题二".to_string()));
        assert!(s.contains(&"标题三".to_string()));
        assert!(!s.iter().any(|x| x == "一级不算"), "一级标题不该进");
    }

    #[test]
    fn per_group_参数与正本同口径() {
        assert_eq!(parse_per_group(None), Ok(5));
        assert_eq!(parse_per_group(Some("")), Ok(5));
        assert_eq!(parse_per_group(Some("3")), Ok(3));
        assert_eq!(parse_per_group(Some("99")), Ok(20), "上限 20");
        assert_eq!(parse_per_group(Some("abc")), Err(()));
    }
}
