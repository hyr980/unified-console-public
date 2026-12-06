use serde::Deserialize;
use std::{fs::File, io::Read, path::Path};

const MAX_BYTES: u64 = 64 * 1024;

#[derive(Deserialize)]
struct Table {
    table: Vec<Word>,
}
#[derive(Deserialize)]
pub(crate) struct Word {
    pub en: String,
    pub zh: String,
    pub v: f64,
    pub a: f64,
    pub d: f64,
    pub category: String,
}

pub(crate) fn analyze(models_root: &Path, text: &str) -> Option<Word> {
    if text.trim().is_empty() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(models_root.join("emotion-word-vad.json"))
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let json = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    let Table { mut table } = serde_json::from_slice(json).ok()?;
    if table.is_empty()
        || table.iter().any(|w| {
            w.en.trim().is_empty()
                || w.zh.trim().is_empty()
                || w.category.trim().is_empty()
                || [w.v, w.a, w.d].iter().any(|x| !(-1.0..=1.0).contains(x))
        })
    {
        return None;
    }

    let mut total = 0.0;
    let (mut v, mut a, mut d) = (0.0, 0.0, 0.0);
    for w in &table {
        if w.en == "neutral" {
            continue;
        }
        if let Some(pos) = text.find(&w.zh) {
            if matches!(
                text[..pos].chars().last(),
                Some('不' | '没' | '别' | '无' | '未' | '非')
            ) {
                continue;
            }
            let weight = (w.v * w.v + w.a * w.a + w.d * w.d).sqrt().max(0.1);
            total += weight;
            v += w.v * weight;
            a += w.a * weight;
            d += w.d * weight;
        }
    }
    if total == 0.0 {
        return None;
    }
    let distance = |w: &Word| {
        (w.v - v / total).powi(2) + (w.a - a / total).powi(2) + (w.d - d / total).powi(2)
    };
    let mut best = 0;
    for i in 1..table.len() {
        if distance(&table[i]) < distance(&table[best]) {
            best = i;
        }
    }
    Some(table.swap_remove(best))
}
