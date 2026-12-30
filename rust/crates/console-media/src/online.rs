//! 只读当前作品页已加载的视频和字幕。上游统一检查成员、分区、账号和页面版本。
//! 不导航、不 seek、不切轨、不请求媒体地址。跨域或受保护的画面由浏览器拒绝。
//! B 站支持裸 BV 或 av 号（离线互转，不触网）；`page` 可选（≥1，分集号），页面
//! 必须是同作品同分集（`?p=` 与 canonical 均核对），分集不一致按 wrong-video 拒绝。
#[path = "local_asr.rs"]
pub(crate) mod local_asr;
use serde_json::{json, Value};

/// BV ↔ AV 离线互转（B 站公开算法，与 bilibili-api-collect / bvid 标准一致）。
const BV_TABLE: &[u8; 58] = b"FcwAPNKTMug3GV5Lj7EJnHpWsx4tb8haYeviqBz6rkCy12mUSDQX9RdoZf";
const BV_XOR: u64 = 23_442_827_791_579;
const BV_MAX: u64 = 1 << 51;
/// 输出 BV 时的字母重排下标（与标准 av2bv 对齐）。
const BV_AV2BV_SWAP: [usize; 4] = [3, 9, 4, 7];

fn bv_char_index(c: u8) -> Option<u64> {
    BV_TABLE.iter().position(|&x| x == c).map(|i| i as u64)
}

/// av 号（十进制数字串）→ BV 号。非法或超界返回 None。
pub fn bvid_from_aid(aid: &str) -> Option<String> {
    if aid.is_empty() || aid.len() > 15 || !aid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = aid.parse().ok()?;
    if n >= BV_MAX { return None; }
    let mut t = (BV_MAX | n) ^ BV_XOR;
    let mut chars = [b'0'; 12];
    chars[0] = b'B';
    chars[1] = b'V';
    chars[2] = b'1';
    // 先低位填充到下标 11..3，与标准算法一致，再交换 3↔9、4↔7。
    let mut i = 11usize;
    while t > 0 {
        chars[i] = BV_TABLE[(t % 58) as usize];
        t /= 58;
        if i <= 3 { break; }
        i -= 1;
    }
    let a = BV_AV2BV_SWAP[0];
    let b = BV_AV2BV_SWAP[1];
    chars.swap(a, b);
    let c = BV_AV2BV_SWAP[2];
    let d = BV_AV2BV_SWAP[3];
    chars.swap(c, d);
    String::from_utf8(chars.to_vec()).ok()
}

/// BV 号 → av 号（十进制串）。非法返回 None。
pub fn aid_from_bvid(bvid: &str) -> Option<String> {
    let b = bvid.as_bytes();
    if b.len() != 12 || &b[..3] != b"BV1" || !b[3..].iter().all(|c| BV_TABLE.contains(c)) {
        return None;
    }
    let mut chars: [u8; 12] = b.try_into().ok()?;
    let a = BV_AV2BV_SWAP[0];
    let bb = BV_AV2BV_SWAP[1];
    chars.swap(a, bb);
    let c = BV_AV2BV_SWAP[2];
    let d = BV_AV2BV_SWAP[3];
    chars.swap(c, d);
    let mut t: u64 = 0;
    for &ch in &chars[3..] {
        t = t.checked_mul(58)?.checked_add(bv_char_index(ch)?)?;
    }
    Some(((t ^ BV_XOR) & !BV_MAX).to_string())
}

/// 规范化 B 站作品标识：12 位 BV（BV1 + 9 位字母数字）或 av+数字（≤15 位）。
/// 返回 (canonical_bvid, aid_opt, page_opt)。page 来自参数或链接 ?p=，1 归一成 None。
pub fn normalize_bili_video(raw_id: &str, page: Option<u32>) -> Result<(String, Option<String>, Option<u32>), String> {
    let id = raw_id.trim();
    let (bvid, aid) = if id.len() == 12 && id.starts_with("BV1") && id.bytes().all(|c| c.is_ascii_alphanumeric()) {
        (id.to_string(), aid_from_bvid(id))
    } else if let Some(digits) = id.strip_prefix("av").or_else(|| id.strip_prefix("AV")) {
        if digits.is_empty() || digits.len() > 15 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err("bvid 不合法（应为 BV1+9 位或 av+数字）".into());
        }
        let b = bvid_from_aid(digits).ok_or_else(|| "bvid 不合法（av 号无法转换为 BV）".to_string())?;
        (b, Some(digits.to_string()))
    } else {
        return Err("bvid 不合法（应为 BV1+9 位字母数字）".into());
    };
    if page == Some(0) { return Err("page 须为 ≥1 的整数".into()); }
    Ok((bvid, aid, page.filter(|p| *p > 1)))
}

fn page_mode(args: &Value) -> Result<Option<u32>, String> {
    match args.get("page") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_u64() {
            Some(p) if (1..=100_000).contains(&p) => Ok(Some(p as u32)),
            _ => Err("page 须为 1..100000 的整数".into()),
        },
    }
}

pub fn prepare(platform: &str, op: &str, args: &Value) -> Result<Value, String> {
    let key = match platform {
        "bili" => "bvid",
        "douyin" => "itemId",
        _ => return Err("不支持的平台".into()),
    };
    let option = match op {
        "current_audio_text" => "seconds",
        "current_frame" => "maxWidth",
        "current_subtitles" => "language",
        "video_seek" => "atSec",
        _ => return Err("不支持的当前视频操作".into()),
    };
    let params = args.as_object().ok_or("参数必须是对象")?;
    if platform == "bili" {
        if params.keys().any(|k| !matches!(k.as_str(), "bvid" | "page" | "cid" | "aid" | "pageCount" | "rawId") && k != option) {
            return Err(format!("只接受 bvid、{option}、page（及服务层核对的分集信息）"));
        }
    } else if params.keys().any(|k| k != key && k != option) {
        return Err(format!("只接受 {key} 和 {option}"));
    }
    let id = args[key].as_str().ok_or_else(|| format!("缺少 {key}"))?;
    let mut out = if platform == "bili" {
        let (bvid, aid, page) = normalize_bili_video(id, page_mode(args)?)?;
        let mut o = json!({ "bvid": bvid });
        // rawId：仅当输入本身是 av 号时带上（页面可能仍停在 /video/av<digits>），脚本只作数字串比对。
        if let (Some(a), true) = (&aid, id.trim().to_ascii_lowercase().starts_with("av")) { o["rawId"] = json!(format!("av{a}")); }
        if let Some(p) = page { o["page"] = json!(p); }
        o
    } else {
        if !((15..=22).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit())) {
            return Err(format!("{key} 不是有效作品 ID"));
        }
        json!({ (key): id })
    };
    if op == "current_audio_text" {
        out[option] = match args.get(option) {
            Some(n) => json!(n.as_u64().filter(|v|(2..=8).contains(v)).ok_or("seconds 必须为 2..8 的整数")?),
            None => json!(5)
        };
    } else if op == "current_frame" {
        let width = match args.get(option) {
            None => 1024,
            Some(n) => n
                .as_u64()
                .filter(|n| (160..=1280).contains(n))
                .ok_or("maxWidth 须为 160..1280 的整数")?,
        };
        out[option] = json!(width);
    } else if op == "current_subtitles" {
        if let Some(v) = args.get(option) {
            let lang = v.as_str().ok_or("language 须为语言标签")?;
            if lang.len() > 35
                || !lang
                    .split('-')
                    .all(|s| (1..=8).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric()))
            {
                return Err("language 须为语言标签".into());
            }
            out[option] = json!(lang.to_ascii_lowercase());
        }
    } else if op == "video_seek" {
        let at = args.get("atSec").and_then(|v| v.as_f64()).ok_or("缺少 atSec（秒）")?;
        if !at.is_finite() || !(0.0..=86400.0).contains(&at) {
            return Err("atSec 须为 0..86400 的有限秒数".into());
        }
        out["atSec"] = json!((at * 1000.0).round() / 1000.0);
    }
    Ok(out)
}

pub fn prepare_watch(platform: &str, args: &Value) -> Result<Value, String> {
    let key = match platform {
        "bili" => "bvid",
        "douyin" => "itemId",
        _ => return Err("不支持的平台".into()),
    };
    let params = args.as_object().ok_or("参数必须是对象")?;
    let allowed = [key, "segments", "seconds", "maxWidth", "includeAudio", "composite", "page", "cid", "aid", "pageCount"];
    if params.keys().any(|k| !allowed.contains(&k.as_str()) || (platform != "bili" && matches!(k.as_str(), "page" | "cid" | "aid" | "pageCount"))) {
        return Err(format!("只接受 {key}、segments、seconds、maxWidth、includeAudio、composite（B 站另有 page）"));
    }
    let id = args[key].as_str().ok_or_else(|| format!("缺少 {key}"))?;
    let page = if platform == "bili" { page_mode(args)? } else { None };
    let mut base = if platform == "bili" {
        let (bvid, aid, page) = normalize_bili_video(id, page)?;
        let mut o = json!({ "bvid": bvid });
        if let (Some(a), true) = (&aid, id.trim().to_ascii_lowercase().starts_with("av")) { o["rawId"] = json!(format!("av{a}")); }
        if let Some(p) = page { o["page"] = json!(p); }
        o
    } else {
        if !((15..=22).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit())) {
            return Err(format!("{key} 不是有效作品 ID"));
        }
        json!({ (key): id })
    };
    let segments = match args.get("segments") {
        None => 2,
        Some(n) => n.as_u64().filter(|v| (1..=6).contains(v)).ok_or("segments 须为 1..6 的整数")?,
    };
    let seconds = match args.get("seconds") {
        None => 5,
        Some(n) => n.as_u64().filter(|v| (2..=8).contains(v)).ok_or("seconds 须为 2..8 的整数")?,
    };
    let max_width = match args.get("maxWidth") {
        None => 480,
        Some(n) => n.as_u64().filter(|v| (160..=1280).contains(v)).ok_or("maxWidth 须为 160..1280 的整数")?,
    };
    let include_audio = match args.get("includeAudio") {
        None => true,
        Some(v) => v.as_bool().ok_or("includeAudio 须为布尔值")?,
    };
    let composite = match args.get("composite") {
        None => true,
        Some(v) => v.as_bool().ok_or("composite 须为布尔值")?,
    };
    let obj = base.as_object_mut().unwrap();
    obj.insert("segments".into(), json!(segments));
    obj.insert("seconds".into(), json!(seconds));
    obj.insert("maxWidth".into(), json!(max_width));
    obj.insert("includeAudio".into(), json!(include_audio));
    obj.insert("composite".into(), json!(composite));
    Ok(base)
}

pub fn prepare_storyboard(platform: &str, args: &Value) -> Result<Value, String> {
    let key = match platform {
        "bili" => "bvid",
        "douyin" => "itemId",
        _ => return Err("不支持的平台".into()),
    };
    let params = args.as_object().ok_or("参数必须是对象")?;
    let allowed = [key, "frames", "startSec", "endSec", "maxWidth", "page", "cid", "aid", "pageCount", "rawId"];
    if params.keys().any(|k| !allowed.contains(&k.as_str()) || (platform != "bili" && matches!(k.as_str(), "page" | "cid" | "aid" | "pageCount" | "rawId"))) {
        return Err(format!("只接受 {key}、frames、startSec、endSec、maxWidth（B 站另有 page）"));
    }
    let id = args[key].as_str().ok_or_else(|| format!("缺少 {key}"))?;
    let page = if platform == "bili" { page_mode(args)? } else { None };
    let mut base = if platform == "bili" {
        let (bvid, aid, page) = normalize_bili_video(id, page)?;
        let mut o = json!({ "bvid": bvid });
        if let (Some(a), true) = (&aid, id.trim().to_ascii_lowercase().starts_with("av")) { o["rawId"] = json!(format!("av{a}")); }
        if o.get("rawId").is_none() {
            if let Some(v) = args.get("rawId") {
                let raw = v
                    .as_str()
                    .filter(|s| s.starts_with("av") && s.len() <= 18 && s[2..].bytes().all(|b| b.is_ascii_digit()))
                    .ok_or("rawId 不合法")?;
                let expected = aid.as_deref().map(|a| format!("av{a}"));
                if expected.as_deref() != Some(raw) {
                    return Err("rawId 与作品 ID 不一致".into());
                }
                o["rawId"] = v.clone();
            }
        }
        if let Some(p) = page { o["page"] = json!(p); }
        o
    } else {
        if !((15..=22).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit())) {
            return Err(format!("{key} 不是有效作品 ID"));
        }
        json!({ (key): id })
    };
    let frames = match args.get("frames") {
        None => 9,
        Some(n) => n.as_u64().filter(|v| (4..=16).contains(v)).ok_or("frames 须为 4..16 的整数")?,
    };
    let max_width = match args.get("maxWidth") {
        None => 1280,
        Some(n) => n.as_u64().filter(|v| (640..=1600).contains(v)).ok_or("maxWidth 须为 640..1600 的整数")?,
    };
    let parse_opt_sec = |name: &str| -> Result<Option<f64>, String> {
        match args.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => {
                let s = v.as_f64().ok_or_else(|| format!("{name} 须为 0..86400 的有限秒数"))?;
                if !s.is_finite() || !(0.0..=86400.0).contains(&s) {
                    return Err(format!("{name} 须为 0..86400 的有限秒数"));
                }
                Ok(Some((s * 1000.0).round() / 1000.0))
            }
        }
    };
    let start_sec = parse_opt_sec("startSec")?;
    let end_sec = parse_opt_sec("endSec")?;
    if let (Some(s), Some(e)) = (start_sec, end_sec) {
        if e <= s {
            return Err("endSec 必须大于 startSec".into());
        }
    }
    let obj = base.as_object_mut().unwrap();
    obj.insert("frames".into(), json!(frames));
    obj.insert("maxWidth".into(), json!(max_width));
    if let Some(s) = start_sec { obj.insert("startSec".into(), json!(s)); }
    if let Some(e) = end_sec { obj.insert("endSec".into(), json!(e)); }
    Ok(base)
}

pub fn build_stitch_script(content_id: &str, max_width: u64, frames: &[(u64, f64, String)]) -> String {
    let items: Vec<Value> = frames
        .iter()
        .map(|(index, at_sec, data_b64)| json!({ "index": index, "atSec": at_sec, "dataBase64": data_b64 }))
        .collect();
    let payload = json!({
        "contentId": content_id,
        "maxWidth": max_width.clamp(480, 1600),
        "frames": items,
    });
    let body = include_str!("stitch_grid.js");
    format!("(async () => {{ const p = {payload}; {body} }})()")
}

pub fn prepare_clip(platform: &str, args: &Value) -> Result<Value, String> {
    let key = match platform {
        "bili" => "bvid",
        "douyin" => "itemId",
        _ => return Err("不支持的平台".into()),
    };
    let params = args.as_object().ok_or("参数必须是对象")?;
    // `rawId` is produced by this same function when the input is a bare av id
    // (`o["rawId"] = "av<digits>"`); `build_script` calls `prepare_clip` a second time
    // on the already-normalized params, so the whitelist must accept it (validated below).
    let allowed = [key, "seconds", "audioOnly", "page", "cid", "aid", "pageCount", "rawId"];
    if params.keys().any(|k| !allowed.contains(&k.as_str()) || (platform != "bili" && k == "page") || (platform != "bili" && k == "rawId")) {
        return Err(format!("只接受 {key}、seconds、audioOnly（B 站另有 page）"));
    }
    let id = args[key].as_str().ok_or_else(|| format!("缺少 {key}"))?;
    let page = if platform == "bili" { page_mode(args)? } else { None };
    let mut base = if platform == "bili" {
        let (bvid, aid, page) = normalize_bili_video(id, page)?;
        let mut o = json!({ "bvid": bvid });
        if let (Some(a), true) = (&aid, id.trim().to_ascii_lowercase().starts_with("av")) { o["rawId"] = json!(format!("av{a}")); }
        // Preserve a caller-supplied (already normalized) rawId only when it matches the
        // av<digits> shape AND the aid derived from this bvid; it is a page-url alias,
        // never an independent target (so a mismatched rawId cannot redirect verification).
        if o.get("rawId").is_none() {
            if let Some(v) = args.get("rawId") {
                let raw = v
                    .as_str()
                    .filter(|s| s.starts_with("av") && s.len() <= 18 && s[2..].bytes().all(|b| b.is_ascii_digit()))
                    .ok_or("rawId 不合法")?;
                let expected = aid.as_deref().map(|a| format!("av{a}"));
                if expected.as_deref() != Some(raw) {
                    return Err("rawId 与作品 ID 不一致".into());
                }
                o["rawId"] = v.clone();
            }
        }
        if let Some(p) = page { o["page"] = json!(p); }
        o
    } else {
        if !((15..=22).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_digit())) {
            return Err(format!("{key} 不是有效作品 ID"));
        }
        json!({ (key): id })
    };
    let seconds = match args.get("seconds") {
        None => 6,
        Some(n) => n.as_u64().filter(|v| (2..=15).contains(v)).ok_or("seconds 须为 2..15 的整数")?,
    };
    let audio_only = match args.get("audioOnly") {
        None => false,
        Some(v) => v.as_bool().ok_or("audioOnly 须为布尔值")?,
    };
    let obj = base.as_object_mut().unwrap();
    obj.insert("seconds".into(), json!(seconds));
    obj.insert("audioOnly".into(), json!(audio_only));
    Ok(base)
}

pub fn build_script(platform: &str, op: &str, params: &Value) -> Result<String, String> {
    // B 站当前视频/分集脚本：prepare_* 已白名单化 bvid/av、page 与普通选项；这里再校验
    // 服务层只读核对 view 详情后注入的 cid/aid/pageCount 与 av 别名（数字串/正整数），防止塞入任意内容。
    let mut approved = match op {
        "video_clip" => prepare_clip(platform, params)?,
        "video_storyboard" => prepare_storyboard(platform, params)?,
        _ => prepare(platform, op, params)?,
    };
    if platform == "bili" {
        let mut extras: Vec<(String, Value)> = Vec::new();
        for k in ["cid", "aid"] {
            if let Some(v) = params.get(k) {
                if !v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 24 && s.bytes().all(|b| b.is_ascii_digit())) {
                    return Err(format!("{k} 须为数字串"));
                }
                extras.push((k.into(), v.clone()));
            }
        }
        if let Some(v) = params.get("pageCount") {
            if !v.as_u64().is_some_and(|n| (1..=100_000).contains(&n)) { return Err("pageCount 不合法".into()); }
            extras.push(("pageCount".into(), v.clone()));
        }
        if let Some(v) = params.get("rawId") {
            if !v.as_str().is_some_and(|s| s.starts_with("av") && s.len() <= 18 && s[2..].bytes().all(|b| b.is_ascii_digit())) {
                return Err("rawId 不合法".into());
            }
            extras.push(("rawId".into(), v.clone()));
        }
        if let Some(obj) = approved.as_object_mut() {
            for (k, v) in extras { obj.insert(k, v); }
        }
    }
    if op == "video_clip" {
        let capture = include_str!("video_clip.js");
        return Ok(format!("(async () => {{ const p = {approved}; {SELECT_VIDEO} {capture} {END} }})()"));
    }
    if op == "video_storyboard" {
        let capture = include_str!("video_storyboard.js");
        return Ok(format!("(async () => {{ const p = {approved}; {SELECT_VIDEO} {capture} {END} }})()"));
    }
    if op == "current_audio_text" {
        let capture = include_str!("current_audio.js");
        return Ok(format!("(async () => {{ const p = {approved}; {SELECT_VIDEO} {capture} {END} }})()"));
    }
    if op == "video_seek" {
        return Ok(format!("(async () => {{ const p = {approved}; {SELECT_VIDEO} {SEEK} {SEEK_END} }})()"));
    }
    let (body, end) = match op {
        "current_frame" => (FRAME, END),
        "current_subtitles" => (SUBTITLES, END),
        _ => return Err("不支持的当前视频操作".into()),
    };
    Ok(format!(
        "(() => {{ const p = {approved}; {SELECT_VIDEO} {body} {end} }})()"
    ))
}

const SELECT_VIDEO: &str = r#"
const fail = (code, missing_reason) => ({ok:false, code, missing_reason});
try {
    const bili = !!p.bvid;
    const contentId = p.bvid || p.itemId;
    const expectedOrigin = bili ? 'https://www.bilibili.com' : 'https://www.douyin.com';
    if (location.origin !== expectedOrigin || window !== window.top)
        return fail('wrong-page-origin','当前页面不是指定平台的作品页');
    const path = location.pathname.match(/^\/video\/([a-zA-Z0-9]+)\/?$/);
    const modal = bili ? null : new URLSearchParams(location.search).get('modal_id');
    // B 站裸 av 的页面可能为 /video/av170001，也可能被重定向到 /video/BV...（或仍停在原 av 路径）。
    // 比对：规范 BV 一致，或页面路径仍是请求的 av 号（离线换算过的那个）；失败一律 wrong-video。
    const pageId = path && path[1] ? path[1] : (modal || '');
    const rawId = String(p.rawId || '');
    const idMatches = pageId === contentId || (bili && rawId && pageId.toLowerCase() === rawId.toLowerCase());
    if (!idMatches)
        return fail('wrong-video','当前作品与请求的作品 ID 不符');
    // 分集校验：请求带 page（≥2）时，页面 ?p= 必须一致；
    // canonical 仅在明确带 p 时才做分集号比较（缺省 p 不假定为首集 p=1），
    // 其余分集一致性由页面 ?p= 与 cid（初始状态 / 播放器）核验保证。
    if (bili) {
        const reqPage = Number(p.page || 1);
        const urlP = new URLSearchParams(location.search).get('p');
        const pageP = urlP === null || urlP === '' ? 1 : Number(urlP);
        if (!Number.isInteger(pageP) || pageP < 1 || pageP !== reqPage)
            return fail('wrong-video','当前作品与请求的分集不符（请求 p=' + reqPage + '，页面 p=' + pageP + '）');
        const canonical = document.querySelector('link[rel="canonical"]')?.href;
        if (canonical) {
            const cu = new URL(canonical);
            if (cu.origin !== expectedOrigin || cu.pathname.replace(/\/$/,'') !== '/video/' + contentId)
                return fail('wrong-video','规范链接与目标作品 ID 不符');
            const cpRaw = cu.searchParams.get('p');
            // 仅当 canonical 明确带 p 时才比较分集号；未带 p 时不把它当首集 p=1。
            if (cpRaw !== null && cpRaw !== '') {
                const cp = Number(cpRaw);
                if (!Number.isInteger(cp) || cp < 1 || cp !== reqPage)
                    return fail('wrong-video','规范链接与目标分集 ID 不符（请求 p=' + reqPage + '，规范链接 p=' + cpRaw + '）');
            }
        }
        // 分集 cid 一致性：页面自带 __INITIAL_STATE__ 时，按请求分集在 pages 中定位 cid，
        // 与当前播放 cid 比对；页面显式带 data-cid（播放器或分集项）时也比对。观察不到就只依赖 ?p=。
        try {
            const st = window.__INITIAL_STATE__;
            const curCid = st && st.cid ? String(st.cid) : '';
            const vd = st && st.videoData;
            const pages = vd && Array.isArray(vd.pages) ? vd.pages : [];
            const sel = pages.find(x => Number(x.page) === reqPage);
            if (sel && curCid && String(sel.cid) !== curCid)
                return fail('wrong-video','当前播放分集的 cid 与请求分集不一致');
            if (p.cid && curCid && String(p.cid) !== curCid)
                return fail('wrong-video','当前播放分集的 cid 与已核对详情不一致');
            window.__ucExpectedCid = (sel && sel.cid) ? String(sel.cid) : (p.cid ? String(p.cid) : '');
            window.__ucObservedCid = curCid || window.__ucExpectedCid;
        } catch (_) {}
    } else {
        const canonical = document.querySelector('link[rel="canonical"]')?.href;
        if (!modal && canonical && new URL(canonical).pathname.replace(/\/$/,'') !== '/video/'+contentId)
            return fail('wrong-video','规范链接与目标作品 ID 不符');
    }
    const selector = bili ? '#bilibili-player video, .bpx-player-video-wrap video' :
        '[data-e2e="feed-active-video"] video, [data-e2e="video-detail"] video, [data-aweme-id] video, .xgplayer video';
    const findPlayers = () => Array.from(document.querySelectorAll(selector)).filter(v => {
        const r = v.getBoundingClientRect();
        const style = getComputedStyle(v);
        if (style.visibility !== 'visible' || Number(style.opacity) === 0 ||
            Math.min(innerWidth, r.right) <= Math.max(0,r.left) ||
            Math.min(innerHeight,r.bottom) <= Math.max(0,r.top)) return false;
        const keys = bili ? ['data-bvid'] : ['data-item-id','data-aweme-id'];
        const ids = keys.map(k => v.closest('['+k+']')?.getAttribute(k)).filter(Boolean);
        // B 站分集 cid 校验：播放器显式带 data-cid 时以它为准，与目标分集 cid 冲突直接拒绝，
        // 分集列表里的 cid 不能推翻播放器的明确冲突；只有播放器未显式给 cid 时，才用分集项 cid 辅助校验。
        if (bili && p.cid) {
            const targetCid = String(p.cid);
            const playerCid = v.closest('[data-cid]')?.getAttribute('data-cid');
            if (playerCid) {
                if (String(playerCid) !== targetCid) return false;
            } else {
                const pageItems = Array.from(document.querySelectorAll('[data-page][data-cid]'));
                const cur = pageItems.find(x => Number(x.getAttribute('data-page')) === Number(p.page || 1));
                const itemCid = cur ? cur.getAttribute('data-cid') : '';
                if (itemCid && String(itemCid) !== targetCid) return false;
            }
        }
        return (ids.length > 0 || !modal) && ids.every(id => id === contentId);
    });
    const candidates = findPlayers();
    if (!candidates.length) return fail('video-missing','未找到与作品对应的可见播放器');
    if (candidates.length !== 1) return fail('video-ambiguous','有多个可见播放器，无法确认当前作品');
    const video = candidates[0];
    const atSec = video.currentTime;
    if (!Number.isFinite(atSec) || video.seeking || video.error)
        return fail('video-not-ready','视频尚未就绪');
"#;

const FRAME: &str = r#"
    if (video.mediaKeys) return fail('frame-protected','受保护的视频不能提帧');
    if (video.readyState < 2 || !video.videoWidth || !video.videoHeight)
        return fail('frame-missing','播放器还没有可读取的画面');
    const canvas = document.createElement('canvas');
    let scale = Math.min(1,p.maxWidth/video.videoWidth,1280/video.videoHeight);
    for (let i=0; i<4; i++) {
        const width = canvas.width = Math.max(1,Math.round(video.videoWidth*scale));
        const height = canvas.height = Math.max(1,Math.round(video.videoHeight*scale));
        const ctx = canvas.getContext('2d');
        if (!ctx) return fail('frame-unavailable','浏览器无法创建画布');
        ctx.drawImage(video,0,0,width,height);
        const png = canvas.toDataURL('image/png');
        const prefix = 'data:image/png;base64,';
        if (!png.startsWith(prefix) || png.length === prefix.length)
            return fail('frame-unavailable','浏览器未返回 PNG 画面');
        if (png.length-prefix.length <= 2*1024*1024)
            return {ok:true,data:{contentId,atSec,width,height,mimeType:'image/png',dataBase64:png.slice(prefix.length)}};
        scale *= 0.7;
    }
    return fail('frame-too-large','画面缩小后仍超过传输上限');
"#;

const SUBTITLES: &str = r#"
    const tracks = Array.from(video.textTracks || []).filter(t =>
        (t.kind === 'subtitles' || t.kind === 'captions') &&
        (!p.language || t.language.toLowerCase() === p.language));
    if (!tracks.length) return fail('subtitle-missing','当前播放器没有匹配的标准字幕轨道');
    const loaded = tracks.filter(t => t.cues && t.cues.length);
    const track = loaded.find(t => t.mode === 'showing') || loaded[0];
    if (!track) return fail('subtitle-unavailable','字幕轨尚未加载或无法读取');
    const cues = [];
    let chars = 0, partial = false;
    const entries = track.cues;
    for (let i=0;i<entries.length;i++) {
        if (i>=1000 || cues.length>=500) {partial=true; break;}
        const {startTime:startSec,endTime:endSec,text:raw} = entries[i];
        const text = typeof raw === 'string' ? raw.trim() : '';
        if (!text || !Number.isFinite(startSec) || !Number.isFinite(endSec) || endSec < startSec) {
            partial = true;
            continue;
        }
        if (chars+text.length > 32000) {partial=true; break;}
        cues.push({startSec,endSec,text});
        chars += text.length;
    }
    if (!cues.length) return fail('subtitle-empty','没有可读的字幕正文');
    return {ok:true,partial,data:{contentId,language:track.language,cues,partial}};
"#;

const END: &str = r#"
} catch (e) {
    if (e && e.name === 'SecurityError') return fail('media-cross-origin','浏览器禁止跨域读取该媒体');
    return fail('media-read-failed','浏览器无法读取当前媒体');
}
"#;

/// 视频定位（受控交互，非只读）：只改当前页面播放器的 currentTime，不导航、不下载、不取流地址。
/// 未对真实站点验证：播放器可能拒绝 seek 或处于受限状态，一律按真实结果失败/返回实际时间。
const SEEK: &str = r##"
    const dur = video.duration;
    if (!Number.isFinite(dur) || dur <= 0) return fail('video-not-ready','播放器尚未给出有效时长');
    const target = Math.min(Math.max(p.atSec, 0), dur);
    if (video.seekable && video.seekable.length > 0) {
        const last = video.seekable.end(video.seekable.length - 1);
        if (target > last + 0.5) return fail('seek-out-of-range','目标时刻超出可播放区间');
    }
    if (Math.abs(atSec - target) < 0.05) {
        return { ok: true, data: { contentId, atSec: Math.round(atSec * 1000) / 1000, requestedSec: target, durationSec: dur } };
    }
    const wait = (ev) => new Promise(resolve => {
        let done = false;
        const finish = (ok) => { if (done) return; done = true; video.removeEventListener(ev, onOk); video.removeEventListener('error', onErr); clearTimeout(timer); resolve(ok); };
        const onOk = () => finish(true);
        const onErr = () => finish(false);
        const timer = setTimeout(() => finish(false), 4000);
        video.addEventListener(ev, onOk, { once: true });
        video.addEventListener('error', onErr, { once: true });
    });
    const settled = wait('seeked');
    try { video.currentTime = target; } catch (e) { return fail('seek-rejected','播放器拒绝定位：' + String(e && e.message || e)); }
    const done = await settled;
    const landedSec = video.currentTime;
    if (!done || !Number.isFinite(landedSec) || Math.abs(landedSec - target) > 1.5)
        return fail('seek-unconfirmed', '定位未在超时内确认（实际时间：' + String(landedSec) + '）');
    return { ok: true, data: { contentId, atSec: Math.round(landedSec * 1000) / 1000, requestedSec: target, durationSec: dur } };
"##;

const SEEK_END: &str = r###"
} catch (e) {
    return fail('seek-failed','浏览器无法定位当前视频：' + String(e && e.message || e));
}
"###;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binds_platform_id_and_normalizes_options() {
        let args = json!({"itemId":"7123456789123456789","language":"zh-CN"});
        let first = prepare("douyin", "current_subtitles", &args).unwrap();
        assert_eq!(first["language"], "zh-cn");
        assert_eq!(
            first,
            prepare("douyin", "current_subtitles", &first).unwrap()
        );
        assert!(prepare("bili", "current_subtitles", &args).is_err());
        assert_eq!(
            prepare("bili", "current_frame", &json!({"bvid":"BV1xx411c7mD"})).unwrap()["maxWidth"],
            1024
        );
    }
    #[test]
    fn rejects_control_parameters_and_malformed_ids() {
        for args in [
            json!({"bvid":"BV1xx411c7mD","atSec":10}),
            json!({"bvid":"BV1xx411c7mD","maxWidth":1281}),
            json!({"bvid":"BV1xx411c7mD","maxWidth":15.1}),
            json!({"bvid":"BV1xx411'7mD"}),
        ] {
            assert!(build_script("bili", "current_frame", &args).is_err());
        }
        assert!(build_script(
            "douyin",
            "current_subtitles",
            &json!({"itemId":"123456789","language":"en';"})
        )
        .is_err());
    }

    #[test]
    fn bili_av_and_page_are_preserved_across_share_and_watch_entries() {
        // 裸 av 号与长链 av 号都归一为 av<digits>，并保留 ?p= 分集。
        let links = crate::p3::recognize_links("看这个 av170001 和 https://www.bilibili.com/video/av170001?p=2 以及 https://www.bilibili.com/video/BV17x411w7KC?p=2");
        assert!(links.iter().any(|l| l.content_id.as_deref() == Some("170001") && l.url == "https://www.bilibili.com/video/av170001"), "{links:?}");
        assert!(links.iter().any(|l| l.content_id.as_deref() == Some("170001") && l.page == Some(2) && l.url == "https://www.bilibili.com/video/av170001?p=2"), "{links:?}");
        assert!(links.iter().any(|l| l.content_id.as_deref() == Some("BV17x411w7KC") && l.page == Some(2) && l.url == "https://www.bilibili.com/video/BV17x411w7KC?p=2"), "{links:?}");
        // 与公开接口核对过：aid=170001 ↔ BV17x411w7KC；aid=2 ↔ BV1xx411c7mD。
        assert_eq!(bvid_from_aid("170001").as_deref(), Some("BV17x411w7KC"));
        assert_eq!(bvid_from_aid("2").as_deref(), Some("BV1xx411c7mD"));
        assert_eq!(aid_from_bvid("BV17x411w7KC").as_deref(), Some("170001"));
        // 四类入口都接受裸 av + page，并归一为 BV + page。
        let av = json!({"bvid": "av170001", "page": 2});
        let f = prepare("bili", "current_frame", &av).unwrap();
        assert_eq!((f["bvid"].as_str(), f["page"].as_u64()), (Some("BV17x411w7KC"), Some(2)));
        let w = prepare_watch("bili", &json!({"bvid": "av170001", "page": 2, "segments": 1})).unwrap();
        assert_eq!((w["bvid"].as_str(), w["page"].as_u64()), (Some("BV17x411w7KC"), Some(2)));
        let c = prepare_clip("bili", &av).unwrap();
        assert_eq!((c["bvid"].as_str(), c["page"].as_u64()), (Some("BV17x411w7KC"), Some(2)));
        assert_eq!(crate::online::normalize_bili_video("av170001", Some(1)).unwrap(), ("BV17x411w7KC".to_string(), Some("170001".to_string()), None));
        // 非法 ID / 非法 page 拒绝。
        assert!(prepare("bili", "current_frame", &json!({"bvid": "av0x1"})).is_err());
        assert!(prepare("bili", "current_frame", &json!({"bvid": "av170001", "page": 0})).is_err());
        assert!(prepare("bili", "current_frame", &json!({"bvid": "BV17x411w7KC", "page": "2"})).is_err());
        // 服务层核对过的 cid/aid/pageCount 可进入脚本；未核对前不得由调用方直接塞入脚本。
        let ok = build_script("bili", "current_frame", &json!({"bvid": "BV17x411w7KC", "page": 2, "cid": "275431", "aid": "170001", "pageCount": 2})).unwrap();
        assert!(ok.contains("\"page\":2") && ok.contains("\"cid\":\"275431\""), "{ok}");
        assert!(build_script("bili", "current_frame", &json!({"bvid": "BV17x411w7KC", "cid": "x';"})).is_err());
        assert!(build_script("bili", "current_frame", &json!({"bvid": "BV17x411w7KC", "page": 2, "cid": "x';"})).is_err());
    }

    #[test]
    fn bili_video_clip_av_with_page_roundtrips_through_prepare_and_build_script() {
        // M5: bare `av` + page=2 through the whole video_clip path:
        // first prepare_clip produces BV + page + rawId(av...); build_script calls
        // prepare_clip a second time on that normalized output and must accept rawId.
        let input = json!({"bvid": "av170001", "page": 2, "seconds": 6});
        let prepared = prepare_clip("bili", &input).unwrap();
        assert_eq!(prepared["bvid"], "BV17x411w7KC");
        assert_eq!(prepared["page"], 2);
        assert_eq!(prepared["rawId"], "av170001");
        assert_eq!(prepared["seconds"], 6);
        assert_eq!(prepared["audioOnly"], false);
        // Second pass (as build_script does): whitelist must accept rawId from the first pass.
        let script = build_script("bili", "video_clip", &prepared).expect("re-validating prepared clip params must succeed");
        assert!(script.contains("\"bvid\":\"BV17x411w7KC\""), "{script}");
        assert!(script.contains("\"page\":2"), "{script}");
        assert!(script.contains("\"rawId\":\"av170001\""), "{script}");
        // With hydrated cid from the service layer, the clip script still round-trips.
        let hydrated = json!({"bvid": prepared["bvid"].clone(), "page": 2, "rawId": "av170001", "seconds": 6, "audioOnly": false, "cid": "275431", "pageCount": 2});
        let script2 = build_script("bili", "video_clip", &hydrated).unwrap();
        assert!(script2.contains("\"cid\":\"275431\""), "{script2}");
        // Mismatched/hostile rawId is still rejected on the second pass.
        let forged = json!({"bvid": "BV17x411w7KC", "rawId": "av999999"});
        assert!(build_script("bili", "video_clip", &forged).is_err(), "rawId for another av must be rejected");
        let hostile = json!({"bvid": "BV17x411w7KC", "rawId": "av';alert(1)//"});
        assert!(build_script("bili", "video_clip", &hostile).is_err(), "non av<digits> rawId must be rejected");
        // Douyin never accepts rawId.
        assert!(prepare_clip("douyin", &json!({"itemId": "7123456789123456789", "rawId": "av1"})).is_err());
    }

    #[test]
    fn bili_select_video_script_rejects_explicit_player_cid_conflict_and_pins_dates_only_when_present() {
        // M4: static contract of the generated SELECT_VIDEO script:
        // - explicit player data-cid mismatch is rejected directly (page-list cid cannot override it)
        // - canonical `p` is only compared when explicitly present (absent p is NOT assumed to be 1)
        let script = build_script("bili", "current_frame", &json!({"bvid": "BV17x411w7KC", "page": 2, "cid": "275431"})).unwrap();
        assert!(
            script.contains("if (playerCid) {\n                if (String(playerCid) !== targetCid) return false;"),
            "player cid conflict must reject directly: {script}"
        );
        assert!(
            !script.contains("cids.every(id => id !== String(p.cid))"),
            "old every() bypass must be gone"
        );
        assert!(
            script.contains("if (cpRaw !== null && cpRaw !== '')"),
            "canonical p must only be compared when explicitly present"
        );
        assert!(
            !script.contains("const cp = cpRaw === null || cpRaw === '' ? 1 : Number(cpRaw)"),
            "canonical missing p must not be coerced to first episode"
        );
    }

    #[test]
    fn video_seek_validates_seconds_and_never_accepts_control_params() {
        let ok = prepare("bili", "video_seek", &json!({"bvid":"BV1xx411c7mD","atSec":36.85})).unwrap();
        assert_eq!(ok["atSec"], 36.85);
        let s = build_script("bili", "video_seek", &ok).unwrap();
        assert!(s.starts_with("(async () => {"), "video_seek must be wrapped in an async IIFE for await");
        assert!(s.contains("await settled"));
        assert_eq!(s.matches("const atSec =").count(), 1, "atSec must not be redeclared in SEEK");
        assert!(s.contains("video.currentTime = target"));
        assert!(s.contains("seeked"));
        assert!(s.contains("'https://www.bilibili.com'"));
        for bad in [
            json!({"bvid":"BV1xx411c7mD","atSec":-1}),
            json!({"bvid":"BV1xx411c7mD","atSec":86401}),
            json!({"bvid":"BV1xx411c7mD","atSec":"36"}),
            json!({"bvid":"BV1xx411c7mD","atSec":10,"seekTo":20}),
            json!({"itemId":"7123456789012345678","atSec":10}),
        ] {
            assert!(build_script("bili", "video_seek", &bad).is_err(), "{bad}");
        }
        assert!(build_script("douyin", "video_seek", &json!({"itemId":"7123456789012345678","atSec":12.5})).is_ok());
    }

    #[test]
    fn all_online_scripts_parse_with_node_if_available() {
        let cases = [
            ("bili", "current_frame", json!({"bvid":"BV1xx411c7mD"})),
            ("bili", "current_subtitles", json!({"bvid":"BV1xx411c7mD"})),
            ("bili", "current_audio_text", json!({"bvid":"BV1xx411c7mD","seconds":5})),
            ("bili", "video_clip", json!({"bvid":"BV1xx411c7mD","seconds":15})),
            ("bili", "video_storyboard", json!({"bvid":"BV1xx411c7mD","frames":9,"startSec":10,"endSec":120})),
            ("douyin", "video_storyboard", json!({"itemId":"7123456789012345678","frames":9})),
            ("bili", "video_seek", json!({"bvid":"BV1xx411c7mD","atSec":36.85})),
            ("douyin", "video_seek", json!({"itemId":"7123456789012345678","atSec":12.5})),
        ];
        for (platform, op, args) in cases {
            let script = build_script(platform, op, &args).unwrap();
            let check = std::process::Command::new("node")
                .args(["-e", "new Function(process.argv[1]);", &script])
                .output();
            if let Ok(out) = check {
                assert!(
                    out.status.success(),
                    "JS syntax check failed for {platform}/{op}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
        let stitch = build_stitch_script("BV1xx411c7mD", 1280, &[(1, 5.0, "AAAA".into()), (2, 12.5, "BBBB".into())]);
        if let Ok(out) = std::process::Command::new("node")
            .args(["-e", "new Function(process.argv[1]);", &stitch])
            .output()
        {
            assert!(
                out.status.success(),
                "JS syntax check failed for stitch_grid: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn video_storyboard_validates_bili_and_douyin_params() {
        let b = prepare_storyboard("bili", &json!({"bvid":"av170001","page":2,"frames":12,"startSec":15,"endSec":90,"maxWidth":1280})).unwrap();
        assert_eq!(b["bvid"], "BV17x411w7KC");
        assert_eq!(b["rawId"], "av170001");
        assert_eq!(b["page"], 2);
        assert_eq!(b["frames"], 12);
        assert!(build_script("bili", "video_storyboard", &b).unwrap().starts_with("(async () => {"));

        let d = prepare_storyboard("douyin", &json!({"itemId":"7123456789012345678"})).unwrap();
        assert_eq!(d["frames"], 9);
        assert_eq!(d["maxWidth"], 1280);
        assert!(build_script("douyin", "video_storyboard", &d).unwrap().contains("https://www.douyin.com"));

        for bad in [
            json!({"bvid":"BV1xx411c7mD","frames":3}),
            json!({"bvid":"BV1xx411c7mD","frames":17}),
            json!({"bvid":"BV1xx411c7mD","startSec":50,"endSec":50}),
            json!({"bvid":"BV1xx411c7mD","startSec":60,"endSec":30}),
            json!({"bvid":"BV1xx411c7mD","maxWidth":320}),
            json!({"bvid":"BV1xx411c7mD","extra":1}),
        ] {
            assert!(prepare_storyboard("bili", &bad).is_err(), "{bad}");
        }
        assert!(prepare_storyboard("douyin", &json!({"itemId":"7123456789012345678","page":2})).is_err());
    }

    #[test]
    fn video_watch_validates_bounds_and_defaults() {
        let def = prepare_watch("bili", &json!({"bvid":"BV1xx411c7mD"})).unwrap();
        assert_eq!(def["segments"], 2);
        assert_eq!(def["seconds"], 5);
        assert_eq!(def["maxWidth"], 480);
        assert_eq!(def["includeAudio"], true);
        assert_eq!(def["composite"], true);

        let custom = prepare_watch("douyin", &json!({"itemId":"7123456789012345678","segments":4,"seconds":8,"maxWidth":720,"includeAudio":false,"composite":false})).unwrap();
        assert_eq!(custom["segments"], 4);
        assert_eq!(custom["includeAudio"], false);
        assert_eq!(custom["composite"], false);

        for bad in [
            json!({"bvid":"BV1xx411c7mD","segments":0}),
            json!({"bvid":"BV1xx411c7mD","segments":7}),
            json!({"bvid":"BV1xx411c7mD","seconds":1}),
            json!({"bvid":"BV1xx411c7mD","maxWidth":100}),
            json!({"bvid":"BV1xx411c7mD","includeAudio":"yes"}),
            json!({"bvid":"BV1xx411c7mD","extra":1}),
        ] {
            assert!(prepare_watch("bili", &bad).is_err(), "{bad}");
        }
    }
}
